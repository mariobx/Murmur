#![forbid(unsafe_code)]

#[cfg(not(target_arch = "wasm32"))]
mod accounts;
mod machine;
mod shared;

use std::cmp::Ordering;

use murmur_core::{
    AppConfig, BackendKind, CodingEvalSummary, DashboardSnapshot, HarnessConnectRequest,
    HarnessKind, HarnessStatus, LocalEngineStatus, MemoryFitStatus, ModelType,
    ProviderStatusEntry, ProviderTestRequest, RemoteNode, RemoteNodeStatus, RemoteProtocol,
    SdkConnectSnippet, SecretString, SubscriptionBridgeStatus, UnifiedModelInfo, WakeLockMode,
    canonical_model_key, default_local_engine_presets, evaluate_model_fit,
    evaluate_provider_statuses,
};
use rust_glass::context::Cursor;
use rust_glass::prelude::*;

use crate::agents::{Access, AgentCommand, AgentsState};
use crate::brands::{BrandTextureAtlas, draw_brand_texture_medallion};
use crate::client::{ClientCommand, LiveDataState};
use crate::wizard::{
    draw_google_colab_companion_card, mask_key_preview, open_https_url, read_system_clipboard,
};
use crate::theme::{
    AccentPreset, BG_ACTIVE, BG_BLACK, BG_CODE, BG_ELEVATED, BG_SURFACE, BORDER, BORDER_STRONG,
    BORDER_SUBTLE, DOT_BAD, DOT_IDLE, DOT_LIVE, DOT_OK, DOT_WARN, SEMANTIC_AMBER, SEMANTIC_PURPLE,
    SEMANTIC_TEAL, TEXT_MUTED, TEXT_PRIMARY, TEXT_SECONDARY, backend_short_label,
    draw_glass_card_frame, draw_rfc_pill, draw_rfc_pill_at, format_gb, remote_health_color,
    remote_probe_summary, remote_probe_tip, truncate_chars,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ModelSortCol {
    #[default]
    Name,
    Backend,
    Size,
    Fit,
    Status,
}

#[derive(Debug, Clone)]
pub struct UiAppearanceState {
    pub accent_preset: AccentPreset,
    pub glass_tint: f32,
    pub reduce_transparency: bool,
    pub reduce_motion: bool,
}

impl Default for UiAppearanceState {
    fn default() -> Self {
        Self {
            accent_preset: AccentPreset::default(),
            glass_tint: 0.35,
            reduce_transparency: false,
            reduce_motion: false,
        }
    }
}

#[derive(Debug, Clone)]
pub struct ModelsSettingsState {
    pub search_query: String,
    pub backend_filter: usize,
    pub sort_col: ModelSortCol,
    pub sort_asc: bool,
    pub wake_lock_idx: usize,
    pub new_node_name: String,
    pub new_node_url: String,
    pub new_node_ephemeral: bool,
    pub new_node_api_key_env: String,
    pub new_node_secret_value: String,
    pub show_secret: bool,
    pub new_node_protocol_idx: usize,
    pub copied_sdk_idx: Option<usize>,
    pub node_action: Option<NodeEditAction>,
    machine: machine::MachineForm,
    pub open_wizard_requested: bool,
    pub test_pulse_requested: bool,
    pub agent_token: TokenField,
    #[cfg(not(target_arch = "wasm32"))]
    accounts: accounts::AccountSettings,
}

/// Holds the agent token only until it is used, and keeps it out of debug output.
#[derive(Clone, Default)]
pub struct TokenField(String);

impl std::fmt::Debug for TokenField {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("TokenField")
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NodeEditAction {
    Add {
        name: String,
        url: String,
        ephemeral: bool,
        api_key_env: Option<String>,
        secret: Option<murmur_core::SecretString>,
        protocol: RemoteProtocol,
    },
    Remove(String),
}

impl Default for ModelsSettingsState {
    fn default() -> Self {
        Self {
            search_query: String::new(),
            backend_filter: 0,
            sort_col: ModelSortCol::Name,
            sort_asc: true,
            wake_lock_idx: 0,
            new_node_name: String::new(),
            new_node_url: String::new(),
            new_node_ephemeral: false,
            new_node_api_key_env: String::new(),
            new_node_secret_value: String::new(),
            show_secret: false,
            new_node_protocol_idx: 0,
            copied_sdk_idx: None,
            node_action: None,
            machine: machine::MachineForm::default(),
            open_wizard_requested: false,
            test_pulse_requested: false,
            agent_token: TokenField::default(),
            #[cfg(not(target_arch = "wasm32"))]
            accounts: accounts::AccountSettings::default(),
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub fn show_models_tab(
    ui: &mut Ui,
    brands: &BrandTextureAtlas,
    state: &mut ModelsSettingsState,
    appearance: &mut UiAppearanceState,
    config: &AppConfig,
    live: &LiveDataState,
    demo_running: bool,
    pending_cmds: &mut Vec<ClientCommand>,
) {
    let snapshot = live.snapshot.as_ref();
    // 1. Available Models Card
    rfc_card(ui, |ui| {
        ui.horizontal(|ui| {
            ui.styled_text(
                "Available Models",
                TextStyle::new(13.5).weight(Weight::Semibold),
                TEXT_PRIMARY,
            );
            if let Some(snap) = snapshot {
                ui.space(6.0);
                let pool_txt = format!(
                    "Pool {:.1} / {:.0} GiB Free",
                    snap.headroom.available_gpu_pool_gb, snap.headroom.total_gpu_pool_gb
                );
                draw_rfc_pill(ui, &pool_txt, Some(DOT_LIVE), false);
            }
        });

        let search_w = (ui.available_width() * 0.40).clamp(180.0, 340.0);
        ui.horizontal(|ui| {
            ui.add(
                TextEdit::new(&mut state.search_query)
                    .hint("Search alias, folder, or description…")
                    .search()
                    .width(search_w),
            );
            ui.space(8.0);
            let filters = ["All", "Ollama", "LM Studio", "llama.cpp", "vLLM/SGLang", "Unsloth/Strata", "Remote"];
            ui.add(Segmented::new(&mut state.backend_filter, &filters).fit());
        });

        ui.space(6.0);

        let mut catalog_models: Vec<UnifiedModelInfo> = snapshot
            .map(|s| s.models.clone())
            .unwrap_or_default();
        if let Some(snap) = snapshot {
            for rn in &snap.remote_nodes {
                if rn.ephemeral
                    && rn.models.is_empty()
                    && !catalog_models.iter().any(|m| {
                        m.node
                            .as_deref()
                            .is_some_and(|n| n.eq_ignore_ascii_case(&rn.name))
                    })
                {
                    catalog_models.push(UnifiedModelInfo {
                        id: format!("{} / (no model listed)", rn.name),
                        object: "model".to_string(),
                        created: snap.ts_epoch as i64,
                        owned_by: BackendKind::Remote,
                        backend: BackendKind::Remote,
                        backend_online: rn.online,
                        loaded: false,
                        available: false,
                        upstream_id: String::new(),
                        folder: None,
                        size_gb: 0.0,
                        aliases: Vec::new(),
                        description: rn.last_success_label(chrono::Utc::now().timestamp_millis()),
                        model_type: ModelType::Chat,
                        node: Some(rn.name.clone()),
                        ephemeral: true,
                        online: Some(rn.online),
                    });
                }
            }
        }
        let models: &[UnifiedModelInfo] = catalog_models.as_slice();
        let query = state.search_query.trim().to_ascii_lowercase();
        let mut rows: Vec<(&UnifiedModelInfo, MemoryFitStatus)> = models
            .iter()
            .filter(|m| match state.backend_filter {
                1 => m.backend == BackendKind::Ollama,
                2 => m.backend == BackendKind::LmStudio,
                3 => matches!(m.backend, BackendKind::LlamaServer | BackendKind::Mlx),
                4 => matches!(m.backend, BackendKind::Vllm | BackendKind::Sglang),
                5 => matches!(m.backend, BackendKind::Unsloth | BackendKind::Strata),
                6 => m.backend == BackendKind::Remote,
                _ => true,
            })
            .filter(|m| {
                if query.is_empty() {
                    return true;
                }
                m.id.to_ascii_lowercase().contains(&query)
                    || m.description.to_ascii_lowercase().contains(&query)
                    || m.aliases
                        .iter()
                        .any(|a| a.to_ascii_lowercase().contains(&query))
                    || m.folder
                        .as_deref()
                        .is_some_and(|f| f.to_ascii_lowercase().contains(&query))
                    || m.node
                        .as_deref()
                        .is_some_and(|n| n.to_ascii_lowercase().contains(&query))
            })
            .map(|m| {
                let status = if m.backend == BackendKind::Remote {
                    MemoryFitStatus::Unknown
                } else if let Some(snap) = snapshot {
                    evaluate_model_fit(m.size_gb, m.loaded, &snap.headroom).status
                } else if m.loaded {
                    MemoryFitStatus::Loaded
                } else {
                    MemoryFitStatus::Unknown
                };
                (m, status)
            })
            .collect();

        rows.sort_by(|(a, fa), (b, fb)| {
            let ord = match state.sort_col {
                ModelSortCol::Name => a.id.to_ascii_lowercase().cmp(&b.id.to_ascii_lowercase()),
                ModelSortCol::Backend => {
                    backend_short_label(a.backend).cmp(backend_short_label(b.backend))
                }
                ModelSortCol::Size => a
                    .size_gb
                    .partial_cmp(&b.size_gb)
                    .unwrap_or(Ordering::Equal),
                ModelSortCol::Fit => fit_rank(*fa).cmp(&fit_rank(*fb)),
                ModelSortCol::Status => b.loaded.cmp(&a.loaded).then(b.available.cmp(&a.available)),
            };
            if state.sort_asc { ord } else { ord.reverse() }
        });

        let total_w = ui.available_width();
        let col_backend = total_w * 0.13;
        let col_size = total_w * 0.11;
        let col_fit = total_w * 0.18;
        let col_status = (total_w * 0.12).max(106.0);
        let col_action = (total_w * 0.12).max(82.0);
        let col_name = (total_w - col_backend - col_size - col_fit - col_status - col_action).max(80.0);

        // Sortable header bar
        let hdr_rect = ui.allocate(vec2(total_w, 26.0));
        let cols = [
            ("MODEL / ALIASES", 0.0, col_name, ModelSortCol::Name),
            ("BACKEND", col_name, col_backend, ModelSortCol::Backend),
            ("SIZE", col_name + col_backend, col_size, ModelSortCol::Size),
            ("FIT CHECK", col_name + col_backend + col_size, col_fit, ModelSortCol::Fit),
            ("STATE", col_name + col_backend + col_size + col_fit, col_status, ModelSortCol::Status),
        ];
        for (label, off, w, col_kind) in cols {
            let r = Rect::from_min_size(vec2(hdr_rect.min.x + off, hdr_rect.min.y), vec2(w, 26.0));
            let active = state.sort_col == col_kind;
            let txt = if active {
                format!("{} {}", label, if state.sort_asc { "▲" } else { "▼" })
            } else {
                label.to_string()
            };
            let id = ui.make_id(("model_sort", label));
            let resp = ui.interact(id, r, Sense::Click);
            if resp.hovered {
                ui.ctx.cursor = Cursor::Pointer;
            }
            if resp.clicked() {
                if active {
                    state.sort_asc = !state.sort_asc;
                } else {
                    state.sort_col = col_kind;
                    state.sort_asc = true;
                }
            }
            let st = TextStyle::new(10.5).weight(Weight::Semibold);
            let lay = ui.layout_text(&txt, &st);
            let fg = if active {
                TEXT_PRIMARY
            } else if resp.hovered {
                TEXT_SECONDARY
            } else {
                TEXT_MUTED
            };
            ui.painter()
                .text(vec2(r.min.x, r.center().y - lay.size.y * 0.5), &lay, fg);
        }
        draw_rfc_divider(ui);

        if rows.is_empty() {
            ui.space(8.0);
            ui.styled_text(
                if models.is_empty() {
                    "No model catalog data available yet."
                } else {
                    "No models match the current search or backend filter."
                },
                TextStyle::new(12.5),
                TEXT_SECONDARY,
            );
            ui.space(4.0);
        } else {
            let old_spacing = ui.spacing;
            ui.spacing = 0.0;
            for (idx, (model, fit_status)) in rows.iter().enumerate() {
                let row_h = 48.0;
                let row_rect = ui.allocate(vec2(total_w, row_h));
                let row_id = ui.make_id(("cat_row", idx, model.id.as_str()));
                let resp = ui.interact(row_id, row_rect, Sense::Hover);
                let hov = ui.ctx.animate_bool(row_id.with("h"), resp.hovered, Tuning::SNAP);

                let name_st = TextStyle::new(13.0).weight(Weight::Semibold);
                let sub_st = TextStyle::new(10.5);
                let val_st = TextStyle::new(12.0).weight(Weight::Medium).mono();
                let badge_st = TextStyle::new(10.5).weight(Weight::Medium).mono();

                let is_remote = model.backend == BackendKind::Remote;
                let remote = model.node.as_deref().and_then(|name| {
                    snapshot?.remote_nodes.iter().find(|rn| rn.name.eq_ignore_ascii_case(name))
                });
                let remote_online = remote.map_or(model.online.unwrap_or(model.backend_online), |rn| rn.online);
                let remote_unavailable = is_remote && !remote_online;
                if resp.hovered && let Some(rn) = remote {
                    let _ = resp.on_hover_text(ui, &remote_probe_tip(rn));
                }
                let name_txt = truncate_chars(&model.id, 34);
                let meta_txt = if !model.aliases.is_empty() {
                    truncate_chars(&format!("aliases: {}", model.aliases.join(", ")), 42)
                } else {
                    truncate_chars(&model.description, 42)
                };
                let eval_match = find_coding_eval(&live.coding_evals, &model.id, &model.upstream_id);
                let eval_pill = eval_match.filter(|e| e.runs > 0).map(|e| {
                    let pct = (e.attempt_1_pass_rate * 100.0).round() as i64;
                    let txt = format!("{pct}% 1st-try · {} runs", e.runs);
                    let dot = if pct >= 75 {
                        DOT_OK
                    } else if pct >= 50 {
                        SEMANTIC_AMBER
                    } else {
                        TEXT_MUTED
                    };
                    (txt, dot, pct >= 75)
                });
                let eval_lay = eval_pill
                    .as_ref()
                    .map(|(txt, _, _)| ui.layout_text(txt, &TextStyle::new(9.5).weight(Weight::Medium).mono()));
                let b_txt = if is_remote {
                    model
                        .node
                        .as_deref()
                        .map(|n| truncate_chars(n, 11))
                        .unwrap_or_else(|| "Remote".to_string())
                } else {
                    backend_short_label(model.backend).to_string()
                };
                let size_txt = if model.size_gb > 0.0 {
                    format_gb(model.size_gb)
                } else {
                    "—".to_string()
                };
                let fit_txt = if is_remote {
                    if model.ephemeral {
                        "EPHEMERAL".to_string()
                    } else {
                        "REMOTE GPU".to_string()
                    }
                } else {
                    fit_status.to_string()
                };
                let state_txt = if is_remote {
                    match remote {
                        Some(rn) if rn.online && rn.models.is_empty() => "No models",
                        Some(rn) => rn.health_label(),
                        None if remote_online => "Online",
                        None => "Unknown",
                    }
                } else if model.loaded {
                    "LOADED"
                } else if model.available {
                    "READY"
                } else if model.backend_online {
                    "MISSING"
                } else {
                    "OFFLINE"
                };

                let name_lay = ui.layout_text(&name_txt, &name_st);
                let meta_lay = ui.layout_text(&meta_txt, &sub_st);
                let b_lay = ui.layout_text(&b_txt, &badge_st);
                let size_lay = ui.layout_text(&size_txt, &val_st);
                let fit_lay = if fit_txt.is_empty() {
                    None
                } else {
                    Some(ui.layout_text(&fit_txt, &badge_st))
                };
                let state_lay = ui.layout_text(state_txt, &badge_st);

                let (f_dot, f_strong) = if remote_unavailable {
                    (DOT_IDLE, false)
                } else if is_remote {
                    (SEMANTIC_TEAL, false)
                } else {
                    match fit_status {
                        MemoryFitStatus::Fits => (DOT_OK, false),
                        MemoryFitStatus::Tight => (DOT_WARN, false),
                        MemoryFitStatus::UnloadFirst => (DOT_BAD, false),
                        MemoryFitStatus::Loaded => (DOT_LIVE, true),
                        MemoryFitStatus::Unknown => (DOT_IDLE, false),
                    }
                };
                let (s_dot, s_strong) = if is_remote {
                    let dot = remote.map(remote_health_color)
                        .unwrap_or(if remote_online { DOT_OK } else { DOT_IDLE });
                    (dot, dot == DOT_OK)
                } else if model.loaded {
                    (DOT_LIVE, true)
                } else if model.available {
                    (DOT_OK, false)
                } else if !model.backend_online {
                    (DOT_BAD, false)
                } else {
                    (DOT_IDLE, false)
                };

                let model_brand_img = brands.image_for(
                    model.node.as_deref().unwrap_or("local"),
                    &model.id,
                    None,
                    Some(model.backend),
                );
                {
                    let mut p = ui.painter();
                    if hov > 0.01 {
                        p.fill(
                            row_rect.expand2(vec2(6.0, -1.0)),
                            6.0,
                            Color::white(0.035 * hov),
                        );
                    }
                    let x0 = row_rect.min.x;
                    let cy = row_rect.center().y;
                    let text_x = if let Some(img) = model_brand_img {
                        let rim = if remote_unavailable {
                            DOT_IDLE
                        } else if is_remote {
                            SEMANTIC_TEAL
                        } else {
                            BORDER_STRONG
                        };
                        draw_brand_texture_medallion(&mut p, vec2(x0 + 13.0, cy), 12.0, img, rim);
                        x0 + 32.0
                    } else {
                        x0
                    };
                    let name_clip = Rect {
                        min: vec2(text_x, row_rect.min.y),
                        max: vec2((x0 + col_name - 8.0).max(text_x + 24.0), row_rect.max.y),
                    }
                    .intersect(p.clip);
                    if name_clip.is_positive() {
                        let old = p.clip;
                        p.clip = name_clip;
                        p.text(
                            vec2(text_x, row_rect.min.y + 8.0),
                            &name_lay,
                            if remote_unavailable {
                                TEXT_SECONDARY
                            } else {
                                TEXT_PRIMARY
                            },
                        );
                        p.text(vec2(text_x, row_rect.min.y + 26.0), &meta_lay, TEXT_MUTED);
                        if let (Some(el), Some((_, edot, estrong))) =
                            (eval_lay.as_ref(), eval_pill.as_ref())
                        {
                            let ep_x = text_x + meta_lay.size.x + 8.0;
                            let ep_w = el.size.x + 18.0;
                            if ep_x + ep_w <= name_clip.max.x {
                                let ep_rect = Rect::from_min_size(
                                    vec2(ep_x, row_rect.min.y + 24.0),
                                    vec2(ep_w, 16.0),
                                );
                                draw_rfc_pill_at(&mut p, ep_rect, el, Some(*edot), *estrong);
                            }
                        }
                        p.clip = old;
                    }

                    let b_extra = if is_remote { 24.0 } else { 16.0 };
                    let b_rect = Rect::from_min_size(
                        vec2(x0 + col_name, cy - 11.0),
                        vec2((b_lay.size.x + b_extra).min(col_backend - 8.0), 22.0),
                    );
                    draw_rfc_pill_at(
                        &mut p,
                        b_rect,
                        &b_lay,
                        if remote_unavailable {
                            Some(DOT_IDLE)
                        } else if is_remote {
                            Some(SEMANTIC_TEAL)
                        } else {
                            None
                        },
                        false,
                    );

                    p.text(
                        vec2(x0 + col_name + col_backend, cy - size_lay.size.y * 0.5),
                        &size_lay,
                        TEXT_SECONDARY,
                    );

                    if let Some(fl) = fit_lay.as_ref() {
                        let f_rect = Rect::from_min_size(
                            vec2(x0 + col_name + col_backend + col_size, cy - 11.0),
                            vec2((fl.size.x + 28.0).min(col_fit - 8.0), 22.0),
                        );
                        draw_rfc_pill_at(&mut p, f_rect, fl, Some(f_dot), f_strong);
                    }

                    let s_rect = Rect::from_min_size(
                        vec2(x0 + col_name + col_backend + col_size + col_fit, cy - 11.0),
                        vec2((state_lay.size.x + 28.0).min(col_status - 8.0), 22.0),
                    );
                    draw_rfc_pill_at(&mut p, s_rect, &state_lay, Some(s_dot), s_strong);
                }

                let act_w = col_action.min(82.0);
                let act_rect = Rect::from_min_size(
                    vec2(
                        row_rect.min.x
                            + col_name
                            + col_backend
                            + col_size
                            + col_fit
                            + col_status,
                        row_rect.center().y - 13.0,
                    ),
                    vec2(act_w, 26.0),
                );
                ui.in_rect(("cat_act", idx), act_rect, |ui| {
                    if is_remote {
                        rfc_action_button(ui, "Remote", Some(s_dot), act_w, false, false);
                    } else if model.loaded {
                        if rfc_action_button(ui, "Unload", Some(DOT_BAD), act_w, true, false) {
                            pending_cmds.push(ClientCommand::UnloadModel {
                                model: model.id.clone(),
                                backend: Some(model.backend),
                            });
                        }
                    } else if model.available && model.backend_online {
                        if rfc_action_button(ui, "Load", Some(DOT_OK), act_w, true, true) {
                            pending_cmds.push(ClientCommand::LoadModel {
                                model: model.id.clone(),
                                backend: Some(model.backend),
                            });
                        }
                    } else {
                        rfc_action_button(ui, "Load", Some(DOT_IDLE), act_w, false, false);
                    }
                });

                if idx + 1 < rows.len() {
                    draw_rfc_divider(ui);
                }
            }
            ui.spacing = old_spacing;
        }
    });

    ui.space(8.0);

    // 2. Display, Wake Lock & Diagnostics Settings (cleanly separated from Providers)
    let wide = ui.available_width() >= 960.0;
    if wide {
        ui.grid(2, 14.0, |ui, col| {
            if col == 0 {
                draw_appearance_section(ui, appearance, state);
            } else {
                draw_wakelock_card(ui, state, config, snapshot);
                ui.space(8.0);
                draw_agent_control_card(ui, &mut state.agent_token, &live.agents, pending_cmds);
                ui.space(8.0);
                draw_diagnostics_card(ui, state, demo_running);
            }
        });
    } else {
        draw_appearance_section(ui, appearance, state);
        ui.space(8.0);
        draw_wakelock_card(ui, state, config, snapshot);
        ui.space(8.0);
        draw_agent_control_card(ui, &mut state.agent_token, &live.agents, pending_cmds);
        ui.space(8.0);
        draw_diagnostics_card(ui, state, demo_running);
    }
}

/// Dedicated Providers tab: vendor presets, API keys, custom endpoints, Google Cloud / Colab,
/// local engines, and copyable SDK / app connection snippets.
pub fn show_providers_tab(
    ui: &mut Ui,
    brands: &BrandTextureAtlas,
    state: &mut ModelsSettingsState,
    config: &AppConfig,
    live: &LiveDataState,
    pending_cmds: &mut Vec<ClientCommand>,
) {
    let snapshot = live.snapshot.as_ref();
    let gateway_base_url = format!("http://127.0.0.1:{}", config.port);
    let fallback_prov = evaluate_provider_statuses(config, &gateway_base_url);
    let prov = live.providers.as_ref().unwrap_or(&fallback_prov);

    #[cfg(not(target_arch = "wasm32"))]
    {
        accounts::show(ui, brands, &mut state.accounts, config, snapshot);
        ui.space(8.0);
    }

    let wide = ui.available_width() >= 960.0;
    if wide {
        ui.grid(2, 14.0, |ui, col| {
            if col == 0 {
                draw_remote_nodes_section(
                    ui,
                    brands,
                    state,
                    config,
                    live,
                    snapshot,
                    &prov.providers,
                    pending_cmds,
                );
            } else {
                draw_google_colab_companion_card(ui, brands, live, pending_cmds);
                ui.space(8.0);
                draw_local_engines_section(ui, snapshot, pending_cmds);
            }
        });
    } else {
        draw_remote_nodes_section(
            ui,
            brands,
            state,
            config,
            live,
            snapshot,
            &prov.providers,
            pending_cmds,
        );
        ui.space(8.0);
        draw_google_colab_companion_card(ui, brands, live, pending_cmds);
        ui.space(8.0);
        draw_local_engines_section(ui, snapshot, pending_cmds);
    }

    ui.space(8.0);
    draw_subscriptions_card(ui, &live.subscriptions);
    ui.space(8.0);
    draw_agent_activity(ui, live, &prov.gateway_base_url, pending_cmds);
    ui.space(8.0);
    draw_sdk_connect_section(ui, state, &prov.gateway_base_url, &prov.sdk_snippets);
}

fn draw_setting_control_row(
    ui: &mut Ui,
    id_salt: &str,
    icon: Icon,
    icon_fg: Color,
    title: &str,
    control_w: f32,
    trailing: impl FnOnce(&mut Ui),
) {
    let w = ui.available_width();
    let r = ui.allocate(vec2(w, 42.0));
    let st = TextStyle::new(13.0).weight(Weight::Medium);
    let l = ui.layout_text(title, &st);
    let x = r.min.x;
    {
        let mut p = ui.painter();
        let b = Rect::from_center_size(vec2(x + 14.0, r.center().y), Vec2::splat(26.0));
        p.fill(b, 6.0, BG_ELEVATED);
        p.stroke(b, 6.0, 1.0, BORDER);
        p.icon(b.center(), 15.0, icon, icon_fg);
        p.text(vec2(x + 38.0, r.center().y - l.size.y * 0.5), &l, TEXT_PRIMARY);
    }
    let left = x + 38.0 + l.size.x + 12.0;
    let max_ctrl = (r.max.x - left).max(60.0);
    let cw = control_w.min(max_ctrl);
    let tr = Rect::from_min_size(vec2(r.max.x - cw, r.min.y), vec2(cw, r.height()));
    ui.row_in_rect(id_salt, tr, trailing);
}

fn draw_appearance_section(
    ui: &mut Ui,
    appearance: &mut UiAppearanceState,
    state: &mut ModelsSettingsState,
) {
    rfc_section(ui, "Appearance", |ui| {
        draw_setting_control_row(
            ui,
            "open_wizard_row",
            Icon::Link,
            SEMANTIC_TEAL,
            "Guided Setup",
            126.0,
            |ui| {
                if rfc_action_button(ui, "Setup Wizard", Some(SEMANTIC_TEAL), 122.0, true, true) {
                    state.open_wizard_requested = true;
                }
            },
        );
        draw_rfc_divider(ui);
        draw_setting_control_row(
            ui,
            "accent_preset_row",
            Icon::Palette,
            appearance.accent_preset.accent_color(),
            "Accent Preset",
            280.0,
            |ui| {
                let mut idx = appearance.accent_preset.index();
                if ui
                    .add(Segmented::new(&mut idx, &AccentPreset::LABELS).width(276.0))
                    .changed()
                {
                    appearance.accent_preset = AccentPreset::from_index(idx);
                }
            },
        );
        draw_rfc_divider(ui);

        draw_setting_control_row(
            ui,
            "glass_tint_row",
            Icon::Drop,
            TEXT_SECONDARY,
            "Glass Tint",
            204.0,
            |ui| {
                let pct = format!("{:>3.0}%", appearance.glass_tint * 100.0);
                let pct_lay = ui.layout_text(&pct, &TextStyle::new(11.5).weight(Weight::Medium).mono());
                let pct_r = ui.allocate(vec2(40.0, 20.0));
                ui.painter().text(
                    vec2(
                        pct_r.max.x - pct_lay.size.x,
                        pct_r.center().y - pct_lay.size.y * 0.5,
                    ),
                    &pct_lay,
                    TEXT_SECONDARY,
                );
                ui.add(Slider::new(&mut appearance.glass_tint, 0.0..=1.0).width(150.0));
            },
        );
        draw_rfc_divider(ui);

        draw_setting_control_row(
            ui,
            "reduce_transparency_row",
            Icon::Eye,
            TEXT_SECONDARY,
            "Reduce Transparency",
            56.0,
            |ui| {
                ui.add(Toggle::new(&mut appearance.reduce_transparency));
            },
        );
        draw_rfc_divider(ui);

        draw_setting_control_row(
            ui,
            "reduce_motion_row",
            Icon::Sliders,
            TEXT_SECONDARY,
            "Reduce Motion",
            56.0,
            |ui| {
                ui.add(Toggle::new(&mut appearance.reduce_motion));
            },
        );
    });
}

fn draw_wakelock_card(
    ui: &mut Ui,
    state: &mut ModelsSettingsState,
    config: &AppConfig,
    snapshot: Option<&DashboardSnapshot>,
) {
    rfc_section(ui, "Power & Wake Lock", |ui| {
        let wl_active = snapshot.map(|s| s.wake_lock.active).unwrap_or(false);
        let wl_mode_str = snapshot
            .map(|s| s.wake_lock.mode)
            .or(config.wake_lock)
            .unwrap_or(WakeLockMode::OnInference);
        state.wake_lock_idx = match wl_mode_str {
            WakeLockMode::OnInference => 0,
            WakeLockMode::Always => 1,
            WakeLockMode::Off => 2,
        };
        let badge = if wl_active { "ACTIVE" } else { "RELEASED" };
        let wl_dot = if wl_active { DOT_OK } else { DOT_IDLE };
        draw_setting_control_row(
            ui,
            "daemon_wakelock_row",
            Icon::Flash,
            if wl_active { DOT_OK } else { TEXT_SECONDARY },
            "Wake Lock",
            318.0,
            |ui| {
                ui.spacing = 0.0;
                draw_rfc_pill(ui, badge, Some(wl_dot), wl_active);
                ui.space(8.0);
                let wl_labels = ["On Infer", "Always", "Off"];
                let seg_w = ui.available_width().clamp(140.0, 224.0);
                ui.add_enabled(false, |ui| {
                    ui.add(Segmented::new(&mut state.wake_lock_idx, &wl_labels).width(seg_w));
                });
            },
        );
        ui.space(4.0);
        ui.styled_text(
            "Keeps this machine awake while local models are actively generating tokens.",
            TextStyle::new(11.0),
            TEXT_MUTED,
        );
    });
}

fn draw_local_engines_section(
    ui: &mut Ui,
    snapshot: Option<&DashboardSnapshot>,
    pending_cmds: &mut Vec<ClientCommand>,
) {
    rfc_card(ui, |ui| {
        let hdr_w = ui.available_width();
        let hdr_r = ui.allocate(vec2(hdr_w, 28.0));
        ui.row_in_rect("local_eng_hdr", hdr_r, |ui| {
            ui.spacing = 0.0;
            ui.styled_text(
                "Local Engines",
                TextStyle::new(13.5).weight(Weight::Semibold),
                TEXT_PRIMARY,
            );
            let btn_w = 80.0;
            let sp = (ui.available_width() - btn_w).max(6.0);
            ui.space(sp);
            if rfc_action_button(ui, "Scan", Some(SEMANTIC_TEAL), btn_w, true, false) {
                pending_cmds.push(ClientCommand::RefreshEngines);
            }
        });
        ui.space(2.0);
        draw_rfc_divider(ui);

        let engines: Vec<LocalEngineStatus> = snapshot
            .filter(|s| !s.local_engines.is_empty())
            .map(|s| s.local_engines.clone())
            .unwrap_or_else(|| {
                default_local_engine_presets()
                    .into_iter()
                    .map(|p| {
                        let online = snapshot
                            .and_then(|s| s.backends.get(&p.id))
                            .map(|b| b.online)
                            .unwrap_or(false);
                        LocalEngineStatus {
                            id: p.id,
                            label: p.label,
                            url: p.default_url,
                            install_url: p.install_url,
                            category: p.category,
                            description: p.description,
                            online,
                            latency_ms: 0.0,
                            models: Vec::new(),
                        }
                    })
                    .collect()
            });

        for (idx, eng) in engines.iter().enumerate() {
            let row_avail = ui.available_width();
            let title_w = ui
                .layout_text(&eng.label, &TextStyle::new(13.0).weight(Weight::Medium))
                .size
                .x;
            let max_ctrl_w = (row_avail - (38.0 + title_w + 14.0)).max(92.0);
            let btn_part = if eng.online { 0.0 } else { 78.0 };
            let dot_part = 18.0;
            let raw_meta = if eng.online {
                format!("{} · {}m", eng.url, eng.models.len())
            } else {
                eng.url.clone()
            };
            let max_meta_w = (max_ctrl_w - dot_part - btn_part).max(0.0);
            let approx_chars = ((max_meta_w / 6.3).floor() as usize).clamp(0, 26);
            let meta = if approx_chars >= 10 {
                truncate_chars(&raw_meta, approx_chars)
            } else {
                String::new()
            };
            let meta_w = if meta.is_empty() {
                0.0
            } else {
                ui.layout_text(&meta, &TextStyle::new(10.5).mono()).size.x + 8.0
            };
            let ctrl_w = (meta_w + dot_part + btn_part).min(max_ctrl_w);
            draw_setting_control_row(
                ui,
                &eng.id,
                Icon::Layers,
                if eng.online { DOT_OK } else { TEXT_SECONDARY },
                &eng.label,
                ctrl_w,
                |ui| {
                    ui.spacing = 0.0;
                    if !meta.is_empty() {
                        ui.styled_text(&meta, TextStyle::new(10.5).mono(), TEXT_MUTED);
                        ui.space(8.0);
                    }
                    let dot_r = ui.allocate(vec2(10.0, 14.0));
                    ui.painter().fill(
                        Rect::from_center_size(dot_r.center(), Vec2::splat(6.0)),
                        Corner::Capsule,
                        if eng.online { DOT_OK } else { DOT_IDLE },
                    );
                    if !eng.online {
                        ui.space(6.0);
                        if rfc_action_button(ui, "Install →", None, 72.0, true, false) {
                            if open_https_url(&eng.install_url) {
                                ui.ctx.toast(
                                    Some(Icon::Link),
                                    format!("Opened {}", eng.install_url),
                                );
                            } else {
                                ui.ctx.copy_text(eng.install_url.clone());
                                ui.ctx.toast(
                                    Some(Icon::Copy),
                                    format!("Copied {}", eng.install_url),
                                );
                            }
                        }
                    }
                },
            );
            if idx + 1 < engines.len() {
                draw_rfc_divider(ui);
            }
        }
    });
}

#[allow(clippy::too_many_arguments)]
fn draw_remote_nodes_section(
    ui: &mut Ui,
    brands: &BrandTextureAtlas,
    state: &mut ModelsSettingsState,
    config: &AppConfig,
    live: &LiveDataState,
    snapshot: Option<&DashboardSnapshot>,
    providers: &[ProviderStatusEntry],
    pending_cmds: &mut Vec<ClientCommand>,
) {
    rfc_card(ui, |ui| {
        // Live Remote, Cloud BYOK & Ephemeral Nodes (config.toml + optional dynamic nodes.json)
        let effective_nodes = config.effective_remote_nodes_with_source();
        let mut display_nodes: Vec<RemoteNodeStatus> = snapshot
            .map(|s| s.remote_nodes.clone())
            .unwrap_or_default();
        for (rn, is_dynamic) in &effective_nodes {
            if !display_nodes
                .iter()
                .any(|d| d.name.eq_ignore_ascii_case(&rn.name))
            {
                display_nodes.push(RemoteNodeStatus {
                    name: rn.name.clone(),
                    url: rn.url.clone(),
                    ephemeral: rn.ephemeral,
                    dynamic: *is_dynamic,
                    online: false,
                    checked_at_ms: None,
                    last_success_ms: None,
                    consecutive_failures: 0,
                    latency_ms: 0.0,
                    models: Vec::new(),
                    active_requests: 0,
                    decode_tps: 0.0,
                    error: None,
                });
            }
        }

        let online_count = display_nodes.iter().filter(|n| n.online).count();
        let node_count_label = if display_nodes.is_empty() {
            "0 nodes".to_string()
        } else {
            format!("{online_count}/{} online", display_nodes.len())
        };
        let hdr_w = ui.available_width();
        let hdr_r = ui.allocate(vec2(hdr_w, 32.0));
        {
            let st = TextStyle::new(13.5).weight(Weight::Semibold);
            let l = ui.layout_text("Connected Providers", &st);
            let mut p = ui.painter();
            let b = Rect::from_center_size(
                vec2(hdr_r.min.x + 14.0, hdr_r.center().y),
                Vec2::splat(26.0),
            );
            p.fill(b, 6.0, BG_ELEVATED);
            p.stroke(b, 6.0, 1.0, BORDER);
            p.icon(b.center(), 15.0, Icon::Link, TEXT_SECONDARY);
            p.text(
                vec2(hdr_r.min.x + 38.0, hdr_r.center().y - l.size.y * 0.5),
                &l,
                TEXT_PRIMARY,
            );
        }
        let pill_w = 136.0;
        let pill_area =
            Rect::from_min_size(vec2(hdr_r.max.x - pill_w, hdr_r.min.y), vec2(pill_w, 32.0));
        ui.row_in_rect("nodes_count", pill_area, |ui| {
            let dot = if online_count > 0 { DOT_OK } else { DOT_IDLE };
            let txt_w = ui
                .layout_text(
                    &node_count_label,
                    &TextStyle::new(11.0).weight(Weight::Medium).mono(),
                )
                .size
                .x
                + 26.0;
            let rem = (ui.available_width() - txt_w).max(0.0);
            if rem > 0.0 {
                ui.space(rem);
            }
            draw_rfc_pill(ui, &node_count_label, Some(dot), online_count > 0);
        });

        draw_rfc_divider(ui);

        if display_nodes.is_empty() {
            ui.styled_text(
                "No providers added yet. Pick a vendor preset below or enter any custom URL.",
                TextStyle::new(11.5),
                TEXT_MUTED,
            );
        }
        let mut draw_nodes = |ui: &mut Ui| {
            let old_spacing = ui.spacing;
            ui.spacing = 0.0;
            for (idx, rn) in display_nodes.iter().enumerate() {
                let row_r = ui.allocate(vec2(ui.available_width(), 44.0));
                let can_remove = !rn.dynamic
                    && config
                        .remote_nodes
                        .iter()
                        .any(|c| c.name.eq_ignore_ascii_case(&rn.name));
                let remove_reserve = if can_remove { 64.0 } else { 0.0 };

                let cfg_node = effective_nodes
                    .iter()
                    .find(|(c, _)| c.name.eq_ignore_ascii_case(&rn.name))
                    .map(|(c, _)| c);
                let has_key = cfg_node
                    .and_then(|c| c.api_key_env.as_deref())
                    .is_some_and(|s| !s.trim().is_empty());
                let effective_proto = cfg_node
                    .map(RemoteNode::effective_protocol)
                    .unwrap_or_else(|| {
                        RemoteNode {
                            name: rn.name.clone(),
                            url: rn.url.clone(),
                            ephemeral: rn.ephemeral,
                            api_key_env: None,
                            protocol: RemoteProtocol::OpenAi,
                        }
                        .effective_protocol()
                    });

                let name_st = TextStyle::new(12.0).weight(Weight::Semibold);
                let tag_st = TextStyle::new(9.5).weight(Weight::Medium).mono();
                let status_st = TextStyle::new(10.0).weight(Weight::Medium).mono();
                let sub_st = TextStyle::new(10.5).mono();

                let name_lay = ui.layout_text(&truncate_chars(&rn.name, 18), &name_st);
                let (status_txt, status_dot, status_strong) = format_remote_node_status(rn);
                let status_lay = ui.layout_text(&status_txt, &status_st);
                let dyn_lay = rn.dynamic.then(|| ui.layout_text("auto", &tag_st));
                let editable = cfg_node.filter(|n| !rn.dynamic && has_key
                    && n.api_key_env.as_deref() != Some(murmur_core::GCLOUD_ADC_ENV_MARKER));
                let key_lay = has_key.then(|| ui.layout_text(
                    if editable.is_some() { "edit key" } else { "auth" }, &tag_st,
                ));
                let proto_badge = match effective_proto {
                    RemoteProtocol::Anthropic => {
                        Some((ui.layout_text("anthropic", &tag_st), SEMANTIC_AMBER))
                    }
                    RemoteProtocol::Gemini => {
                        Some((ui.layout_text("gemini", &tag_st), SEMANTIC_PURPLE))
                    }
                    RemoteProtocol::OpenAi => None,
                };

                let summary = remote_probe_summary(rn, chrono::Utc::now().timestamp_millis());
                let summary_lay = ui.layout_text(&summary, &sub_st);
                let url_chars = ((row_r.width() - summary_lay.size.x - 40.0) / 6.4) as usize;
                let url_lay = ui.layout_text(&truncate_chars(&rn.url, url_chars.min(46)), &sub_st);
                let hover_area = Rect {
                    min: row_r.min,
                    max: vec2(row_r.max.x - remove_reserve, row_r.max.y),
                };
                let sense = if editable.is_some() { Sense::Click } else { Sense::Hover };
                let hover = ui.interact(ui.make_id(("remote_health", idx)), hover_area, sense);
                if hover.clicked && let Some(node) = editable {
                    state.new_node_name.clone_from(&node.name);
                    state.new_node_url.clone_from(&node.url);
                    state.new_node_api_key_env = node.api_key_env.clone().unwrap_or_default();
                    state.new_node_protocol_idx = protocol_to_idx(effective_proto);
                    state.new_node_ephemeral = node.ephemeral;
                    state.new_node_secret_value.clear();
                    state.show_secret = false;
                    ui.ctx.toast(Some(Icon::Info), "Paste a replacement below, then Test and Save Key.");
                }
                if hover.hovered {
                    let mut tip = remote_probe_tip(rn);
                    if editable.is_some() {
                        tip.push_str("\nClick to test or replace this connection’s key.");
                    }
                    if rn.online && let Some(first) = rn.models.first() {
                        tip.push_str(&format!("\n{}", truncate_chars(first, 64)));
                    }
                    let _ = hover.on_hover_text(ui, &tip);
                }

                {
                    let mut p = ui.painter();
                    let line1_y = row_r.min.y + 13.0;
                    let line2_y = row_r.min.y + 32.0;

                    let st_w = (status_lay.size.x + 24.0).min((row_r.width() * 0.42).min(200.0));
                    let st_rect = Rect::from_min_size(
                        vec2(row_r.max.x - remove_reserve - st_w, line1_y - 10.0),
                        vec2(st_w, 20.0),
                    );
                    let right_limit = st_rect.min.x - 8.0;

                    // Line 1: status dot + node name + optional auto / auth / protocol tags + right status pill
                    let dot_x = row_r.min.x + 8.0;
                    p.fill(
                        Rect::from_center_size(vec2(dot_x, line1_y), Vec2::splat(6.5)),
                        Corner::Capsule,
                        status_dot,
                    );
                    let mut lx = row_r.min.x + 19.0;
                    let name_fg = if rn.online {
                        TEXT_PRIMARY
                    } else {
                        TEXT_SECONDARY
                    };
                    p.text(vec2(lx, line1_y - name_lay.size.y * 0.5), &name_lay, name_fg);
                    lx += name_lay.size.x + 6.0;

                    if let Some(ref dl) = dyn_lay {
                        let w = dl.size.x + 10.0;
                        if lx + w <= right_limit {
                            let r = Rect::from_min_size(vec2(lx, line1_y - 8.5), vec2(w, 17.0));
                            p.fill(r, 4.0, BG_ELEVATED);
                            p.stroke(r, 4.0, 1.0, BORDER_SUBTLE);
                            p.text_centered(r, dl, TEXT_MUTED, 1.0);
                            lx += w + 5.0;
                        }
                    }
                    if let Some(ref kl) = key_lay {
                        let w = kl.size.x + 10.0;
                        if lx + w <= right_limit {
                            let r = Rect::from_min_size(vec2(lx, line1_y - 8.5), vec2(w, 17.0));
                            p.fill(r, 4.0, BG_ELEVATED);
                            p.stroke(r, 4.0, 1.0, BORDER_SUBTLE);
                            p.text_centered(r, kl, SEMANTIC_TEAL, 1.0);
                            lx += w + 5.0;
                        }
                    }
                    if let Some((ref pl, p_col)) = proto_badge {
                        let w = pl.size.x + 10.0;
                        if lx + w <= right_limit {
                            let r = Rect::from_min_size(vec2(lx, line1_y - 8.5), vec2(w, 17.0));
                            p.fill(r, 4.0, BG_ELEVATED);
                            p.stroke(r, 4.0, 1.0, BORDER_SUBTLE);
                            p.text_centered(r, pl, p_col, 1.0);
                        }
                    }

                    draw_rfc_pill_at(
                        &mut p,
                        st_rect,
                        &status_lay,
                        Some(status_dot),
                        status_strong,
                    );

                    // Prefer the last confirmed check over the URL on narrow cards.
                    let summary_x = row_r.max.x - summary_lay.size.x;
                    if url_chars >= 8 && row_r.min.x + 30.0 + url_lay.size.x <= summary_x {
                        p.text(
                            vec2(row_r.min.x + 19.0, line2_y - url_lay.size.y * 0.5),
                            &url_lay,
                            TEXT_MUTED,
                        );
                    }
                    p.text(
                        vec2(summary_x.max(row_r.min.x + 19.0), line2_y - summary_lay.size.y * 0.5),
                        &summary_lay,
                        TEXT_SECONDARY,
                    );
                }

                if can_remove {
                    let rm_rect = Rect::from_min_size(
                        vec2(row_r.max.x - 58.0, row_r.min.y + 3.0),
                        vec2(58.0, 20.0),
                    );
                    ui.in_rect(("rm_node", idx), rm_rect, |ui| {
                        let resp = ui.allocate_response(vec2(58.0, 20.0), Sense::Click);
                        if resp.hovered {
                            ui.ctx.cursor = Cursor::Pointer;
                        }
                        let st = TextStyle::new(10.0).weight(Weight::Medium);
                        let lay = ui.layout_text("Remove", &st);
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
                            state.node_action = Some(NodeEditAction::Remove(rn.name.clone()));
                        }
                    });
                }

                if idx + 1 < display_nodes.len() {
                    draw_rfc_divider(ui);
                }
            }
            ui.spacing = old_spacing;
        };
        if display_nodes.len() > 6 {
            ScrollArea::new().id("connected_providers").height(270.0).show(ui, draw_nodes);
        } else {
            draw_nodes(ui);
        }
        shared::show(ui, live);
        machine::show(ui, state, config, live, pending_cmds);

        // Vendor Presets (with full-color vendor logos!)
        ui.space(6.0);
        draw_rfc_divider(ui);
        ui.space(4.0);
        draw_provider_preset_strip(ui, brands, state, providers, config, &effective_nodes);

        // Add Custom Provider + API Key Form
        ui.space(6.0);
        draw_rfc_divider(ui);
        ui.space(4.0);
        draw_add_remote_node_form(ui, state, config, live, providers, pending_cmds);
    });
}

// The standard combo draws every item in one popup. Use a bounded menu so the
// last provider remains reachable on small screens and with large account lists.
pub(super) fn pick_account_option(ui: &mut Ui, id: &'static str, selected: &str, choices: &[&str]) -> Option<usize> {
    let width = ui.available_width().min(420.0);
    let chars = ((width - 62.0) / 9.0).max(8.0) as usize;
    let mut chosen = None;
    let button = MenuButton::new(&truncate_chars(selected, chars)).chevron()
        .min_width(width).menu_width(width).show(ui, |ui| {
            let height = choices.len().min(6) as f32 * 36.0;
            ui.spacing = 0.0;
            ScrollArea::new().id(id).height(height).show_rows(ui, 36.0, choices.len(), |ui, rows| {
                for index in rows {
                    let name = choices[index];
                    let label = truncate_chars(name, chars);
                    let row = ui.add(MenuItem::new(&label).checked(name == selected));
                    if row.clicked {
                        chosen = Some(index);
                    }
                    if name.chars().count() > chars {
                        let _ = row.on_hover_text(ui, name);
                    }
                }
            });
        });
    if chosen.is_some() {
        ui.ctx.set_popup(button.id, false);
    }
    chosen
}

// Repeated clicks prepare a new identity. Do not put the previous key or an
// already bound key reference in a new provider's form.
pub(crate) fn provider_slot(
    entry: &ProviderStatusEntry,
    config: &AppConfig,
    nodes: &[(RemoteNode, bool)],
) -> (String, String) {
    let base = &entry.preset.id;
    let key = entry.detected_env_key.as_ref().or_else(|| entry.preset.env_keys.first())
        .map(String::as_str).unwrap_or("");
    // ADC names an authentication mechanism, not an API key.
    let numbered = !key.is_empty() && key != murmur_core::GCLOUD_ADC_ENV_MARKER;
    let first = if entry.configured { 2 } else { 1 };
    for n in first.. {
        let name = if n == 1 { base.clone() } else { format!("{base}-{n}") };
        let env = if n == 1 || !numbered { key.to_string() } else { format!("{key}_{n}") };
        if nodes.iter().any(|(node, _)| node.name.eq_ignore_ascii_case(&name)
            || (numbered && node.api_key_env.as_deref().is_some_and(|k| k.trim().eq_ignore_ascii_case(&env))))
            || (n > 1 && numbered && config.resolve_env_secret_source(&env).is_some())
        {
            continue;
        }
        return (name, env);
    }
    unreachable!()
}

fn select_provider_preset(
    state: &mut ModelsSettingsState,
    entry: &ProviderStatusEntry,
    config: &AppConfig,
    nodes: &[(RemoteNode, bool)],
) {
    (state.new_node_name, state.new_node_api_key_env) = provider_slot(entry, config, nodes);
    state.new_node_secret_value.clear();
    state.show_secret = false;
    state.new_node_url = entry.preset.default_url.clone();
    state.new_node_protocol_idx = protocol_to_idx(entry.preset.protocol);
    state.new_node_ephemeral = true;
}

fn draw_provider_preset_strip(
    ui: &mut Ui,
    brands: &BrandTextureAtlas,
    state: &mut ModelsSettingsState,
    providers: &[ProviderStatusEntry],
    config: &AppConfig,
    nodes: &[(RemoteNode, bool)],
) {
    let mut detected_keys: Vec<&str> = Vec::new();
    for entry in providers {
        if entry.key_detected
            && let Some(ref key) = entry.detected_env_key
            && !detected_keys.contains(&key.as_str())
        {
            detected_keys.push(key.as_str());
        }
    }
    let detected_count = detected_keys.len();
    let badge_label = if detected_count == 1 {
        "1 key found".to_string()
    } else if detected_count > 1 {
        format!("{detected_count} keys found")
    } else {
        "Env-only keys".to_string()
    };

    let avail_w = ui.available_width();
    let hdr_r = ui.allocate(vec2(avail_w, 22.0));
    {
        let title_st = TextStyle::new(11.5).weight(Weight::Semibold);
        let title_lay = ui.layout_text("Vendor Presets", &title_st);
        let badge_st = TextStyle::new(10.0).weight(Weight::Medium).mono();
        let badge_lay = ui.layout_text(&badge_label, &badge_st);
        let badge_w = badge_lay.size.x + 24.0;
        let mut p = ui.painter();
        p.text(
            vec2(hdr_r.min.x, hdr_r.center().y - title_lay.size.y * 0.5),
            &title_lay,
            TEXT_SECONDARY,
        );
        if hdr_r.min.x + title_lay.size.x + 12.0 + badge_w <= hdr_r.max.x {
            let br = Rect::from_min_size(
                vec2(hdr_r.max.x - badge_w, hdr_r.center().y - 10.0),
                vec2(badge_w, 20.0),
            );
            draw_rfc_pill_at(
                &mut p,
                br,
                &badge_lay,
                Some(if detected_count > 0 { DOT_OK } else { DOT_IDLE }),
                detected_count > 0,
            );
        }
    }

    // Crisp subtle subtitle noting detected unconfigured env keys (never exposing raw secret values)
    let mut ready_env_keys: Vec<&str> = Vec::new();
    for entry in providers {
        if entry.key_detected
            && !entry.configured
            && let Some(ref key) = entry.detected_env_key
            && !ready_env_keys.contains(&key.as_str())
        {
            ready_env_keys.push(key.as_str());
        }
    }

    let old_spacing = ui.spacing;
    ui.spacing = 4.0;

    if !ready_env_keys.is_empty() {
        let sub_txt = format!(
            "{} found in env. Click a green preset to fill the form.",
            ready_env_keys.join(", ")
        );
        let wrap_w = (avail_w - 16.0).max(120.0);
        let sub_lay = ui.layout_text(&sub_txt, &TextStyle::new(10.5).mono().wrap(wrap_w));
        let sub_r = ui.allocate(vec2(avail_w, sub_lay.size.y.max(15.0)));
        let mut p = ui.painter();
        p.fill(
            Rect::from_center_size(vec2(sub_r.min.x + 4.0, sub_r.min.y + 7.5), Vec2::splat(5.5)),
            Corner::Capsule,
            DOT_OK,
        );
        p.text(vec2(sub_r.min.x + 13.0, sub_r.min.y), &sub_lay, TEXT_SECONDARY);
    } else {
        ui.styled_text(
            "Pick a preset or enter a custom URL. Pick the same preset again for another account with its own key.",
            TextStyle::new(10.5).wrap(avail_w),
            TEXT_MUTED,
        );
    }

    // Wrapping flow grid of compact OLED glass preset chips
    let chip_h = 26.0;
    let gap_x = 6.0;
    let gap_y = 6.0;
    let flow_w = ui.available_width().max(120.0);
    let label_st = TextStyle::new(11.0).weight(Weight::Medium);
    let added_st = TextStyle::new(9.5).weight(Weight::Medium).mono();
    let added_lay = ui.layout_text("+ another", &added_st);

    let mut layouts = Vec::with_capacity(providers.len());
    let mut imgs = Vec::with_capacity(providers.len());
    let mut placements = Vec::with_capacity(providers.len());
    let mut cur_x = 0.0_f32;
    let mut cur_y = 0.0_f32;

    for (idx, entry) in providers.iter().enumerate() {
        let lbl = ui.layout_text(&entry.preset.label, &label_st);
        let b_img = brands.image_for(
            &entry.preset.id,
            &entry.preset.label,
            Some(&entry.preset.default_url),
            None,
        );
        let extra_added = if entry.configured {
            6.0 + 10.0 + 3.0 + added_lay.size.x
        } else {
            0.0
        };
        let extra_icon = if b_img.is_some() { 16.0 } else { 0.0 };
        let chip_w = (9.0 + 6.0 + 6.0 + extra_icon + lbl.size.x + extra_added + 9.0).min(flow_w);
        if cur_x > 0.0 && cur_x + chip_w > flow_w {
            cur_x = 0.0;
            cur_y += chip_h + gap_y;
        }
        placements.push((idx, cur_x, cur_y, chip_w));
        layouts.push(lbl);
        imgs.push(b_img);
        cur_x += chip_w + gap_x;
    }

    let total_h = if placements.is_empty() {
        0.0
    } else {
        cur_y + chip_h
    };
    let flow_rect = ui.allocate(vec2(flow_w, total_h));

    for (idx, rx, ry, rw) in placements {
        let entry = &providers[idx];
        let lbl = &layouts[idx];
        let b_img = imgs[idx];
        let chip_rect = Rect::from_min_size(
            vec2(flow_rect.min.x + rx, flow_rect.min.y + ry),
            vec2(rw, chip_h),
        );
        let chip_id = ui.make_id(("byok_preset", entry.preset.id.as_str()));
        let resp = ui.interact(chip_id, chip_rect, Sense::Click);
        if resp.hovered {
            ui.ctx.cursor = Cursor::Pointer;
        }
        let hov = ui
            .ctx
            .animate_bool(chip_id.with("hov"), resp.hovered, Tuning::SNAP);
        let name = state.new_node_name.trim();
        let selected = name.eq_ignore_ascii_case(&entry.preset.id)
            || (state.new_node_url == entry.preset.default_url
                && name.rsplit_once('-').is_some_and(|(base, suffix)| {
                    base.eq_ignore_ascii_case(&entry.preset.id) && suffix.parse::<usize>().is_ok()
                }));

        let bg = if selected {
            BG_ACTIVE
        } else if entry.configured {
            BG_BLACK.lerp(BG_ELEVATED, hov)
        } else {
            BG_ELEVATED.lerp(BG_ACTIVE, hov)
        };
        let border = if selected || hov > 0.3 {
            BORDER_STRONG
        } else if entry.key_detected && !entry.configured {
            DOT_OK.alpha(0.38)
        } else if entry.configured {
            BORDER_SUBTLE
        } else {
            BORDER
        };
        let fg = if selected || hov > 0.3 || (entry.key_detected && !entry.configured) {
            TEXT_PRIMARY
        } else if entry.configured {
            TEXT_MUTED
        } else {
            TEXT_SECONDARY
        };
        let dot_col = if entry.key_detected { DOT_OK } else { DOT_IDLE };

        {
            let mut p = ui.painter();
            let corner = Corner::Radius(7.0);
            p.fill(chip_rect, corner, bg);
            p.stroke(chip_rect, corner, 1.0, border);

            let cy = chip_rect.center().y;
            let mut tx = chip_rect.min.x + 8.0;
            p.fill(
                Rect::from_center_size(vec2(tx + 3.0, cy), Vec2::splat(5.5)),
                Corner::Capsule,
                dot_col,
            );
            tx += 10.0;
            if let Some(img) = b_img {
                let ir = Rect::from_center_size(vec2(tx + 7.0, cy), Vec2::splat(13.0));
                p.image(ir, Corner::Radius(2.0), img, rect(0.0, 0.0, 1.0, 1.0), Color::WHITE);
                tx += 17.0;
            }
            p.text(vec2(tx, cy - lbl.size.y * 0.5), lbl, fg);
            tx += lbl.size.x;

            if entry.configured {
                tx += 6.0;
                p.icon(vec2(tx + 5.0, cy), 10.0, Icon::Check, DOT_OK.alpha(0.75));
                tx += 13.0;
                p.text(
                    vec2(tx, cy - added_lay.size.y * 0.5),
                    &added_lay,
                    TEXT_MUTED,
                );
            }
        }

        let tip = if entry.configured {
            format!("{} (add another connection)", entry.preset.description)
        } else if let Some(ref key) = entry.detected_env_key {
            format!("{} ({key} found in env, click to fill)", entry.preset.description)
        } else if let Some(first_key) = entry.preset.env_keys.first() {
            format!(
                "{} (uses {first_key}, click to fill)",
                entry.preset.description
            )
        } else {
            entry.preset.description.clone()
        };
        let _ = resp.on_hover_text(ui, &tip);

        if resp.clicked() {
            select_provider_preset(state, entry, config, nodes);
        }
    }

    ui.spacing = old_spacing;
}

fn draw_add_remote_node_form(
    ui: &mut Ui,
    state: &mut ModelsSettingsState,
    config: &AppConfig,
    live: &LiveDataState,
    providers: &[ProviderStatusEntry],
    pending_cmds: &mut Vec<ClientCommand>,
) {
    let env_name = state.new_node_api_key_env.trim();
    let env_key_found = !env_name.is_empty()
        && (providers.iter().any(|p| {
            p.key_detected
                && p.detected_env_key
                    .as_deref()
                    .is_some_and(|k| k == env_name)
        }) || config.resolve_env_secret(env_name).is_some());

    let avail_w = ui.available_width();
    let hdr_r = ui.allocate(vec2(avail_w, 22.0));
    {
        let title_st = TextStyle::new(11.5).weight(Weight::Semibold);
        let editing = config.remote_nodes.iter().any(|n| n.name.eq_ignore_ascii_case(state.new_node_name.trim()));
        let title_lay = ui.layout_text(if editing { "Update key" } else { "Add Provider" }, &title_st);
        let env_pill_lay = (!env_name.is_empty()).then(|| {
            let status_txt = if env_key_found {
                format!("{env_name}: Key found")
            } else {
                format!("{env_name}: Not in env")
            };
            ui.layout_text(
                &truncate_chars(&status_txt, 34),
                &TextStyle::new(10.0).weight(Weight::Medium).mono(),
            )
        });
        let mut p = ui.painter();
        p.text(
            vec2(hdr_r.min.x, hdr_r.center().y - title_lay.size.y * 0.5),
            &title_lay,
            TEXT_MUTED,
        );
        if let Some(ref st_lay) = env_pill_lay {
            let pw = st_lay.size.x + 24.0;
            if hdr_r.min.x + title_lay.size.x + 12.0 + pw <= hdr_r.max.x {
                let pr = Rect::from_min_size(
                    vec2(hdr_r.max.x - pw, hdr_r.center().y - 10.0),
                    vec2(pw, 20.0),
                );
                draw_rfc_pill_at(
                    &mut p,
                    pr,
                    st_lay,
                    Some(if env_key_found { DOT_OK } else { DOT_WARN }),
                    env_key_found,
                );
            }
        }
    }

    let old_spacing = ui.spacing;
    ui.spacing = 6.0;

    // Row 1: Name + Base URL
    ui.horizontal(|ui| {
        ui.spacing = 6.0;
        let total_w = ui.available_width();
        let gap = 6.0;
        let name_w = ((total_w - gap) * 0.28).clamp(88.0, 170.0);
        let url_w = (total_w - name_w - gap).max(120.0);
        ui.add(
            TextEdit::new(&mut state.new_node_name)
                .hint("Name (e.g. nous)")
                .width(name_w),
        );
        ui.add(
            TextEdit::new(&mut state.new_node_url)
                .hint("https://inference-api.nousresearch.com/v1 or custom URL")
                .width(url_w),
        );
    });

    // Row 2: API Key Env + Protocol toggle + Ephemeral toggle + Add button
    let row2_w = ui.available_width();
    let gap = 6.0;
    let add_w = 56.0;
    let eph_w = 82.0;
    let proto_w = measure_protocol_selector_width(ui);
    let single_row_env_w = row2_w - proto_w - eph_w - add_w - gap * 3.0;

    let can_add = |state: &ModelsSettingsState| !state.new_node_name.trim().is_empty()
        && !state.new_node_url.trim().is_empty()
        && !config.remote_nodes.iter().any(|n| n.name.eq_ignore_ascii_case(state.new_node_name.trim()));
    let mut trigger_add = false;
    if single_row_env_w >= 112.0 {
        ui.horizontal(|ui| {
            ui.spacing = gap;
            ui.add(
                TextEdit::new(&mut state.new_node_api_key_env)
                    .hint("Env var e.g. KIMI_API_KEY")
                    .width(single_row_env_w),
            );
            draw_protocol_selector(ui, &mut state.new_node_protocol_idx);
            if rfc_action_button(
                ui,
                "Ephemeral",
                Some(if state.new_node_ephemeral {
                    SEMANTIC_TEAL
                } else {
                    DOT_IDLE
                }),
                eph_w,
                true,
                state.new_node_ephemeral,
            ) {
                state.new_node_ephemeral = !state.new_node_ephemeral;
            }
            let can_add = can_add(state);
            if rfc_action_button(ui, "Add", Some(DOT_OK), add_w, can_add, can_add) {
                trigger_add = true;
            }
        });
    } else {
        // Ultra-narrow graceful wrap fallback so controls never clip or overlap
        ui.horizontal(|ui| {
            ui.spacing = gap;
            let env_w = (ui.available_width() - proto_w - gap).max(100.0);
            ui.add(
                TextEdit::new(&mut state.new_node_api_key_env)
                    .hint("Env var e.g. KIMI_API_KEY")
                    .width(env_w),
            );
            draw_protocol_selector(ui, &mut state.new_node_protocol_idx);
        });
        ui.horizontal(|ui| {
            ui.spacing = gap;
            if rfc_action_button(
                ui,
                "Ephemeral",
                Some(if state.new_node_ephemeral {
                    SEMANTIC_TEAL
                } else {
                    DOT_IDLE
                }),
                eph_w,
                true,
                state.new_node_ephemeral,
            ) {
                state.new_node_ephemeral = !state.new_node_ephemeral;
            }
            let can_add = can_add(state);
            if rfc_action_button(ui, "Add", Some(DOT_OK), add_w, can_add, can_add) {
                trigger_add = true;
            }
        });
    }

    if trigger_add {
        let name = state.new_node_name.trim().to_string();
        let url = state.new_node_url.trim().trim_end_matches('/').to_string();
        let api_key_env = {
            let trimmed = state.new_node_api_key_env.trim();
            if trimmed.is_empty() {
                None
            } else {
                Some(trimmed.to_string())
            }
        };
        let mut secret = None;
        let nodes = config.effective_remote_nodes();
        if name.is_empty() || name.len() > 64 || name.contains('/')
            || nodes.iter().any(|node| node.name.eq_ignore_ascii_case(&name))
            || !(url.starts_with("https://") || url.starts_with("http://"))
        {
            ui.ctx.toast(Some(Icon::Warning), "Use a unique provider name and an HTTP or HTTPS URL.");
            ui.spacing = old_spacing;
            return;
        }
        if !state.new_node_secret_value.trim().is_empty() {
            let Some(ref env_k) = api_key_env else {
                ui.ctx.toast(Some(Icon::Warning), "Enter an environment variable name for this key.");
                ui.spacing = old_spacing;
                return;
            };
            if env_k == murmur_core::GCLOUD_ADC_ENV_MARKER
                || nodes.iter().any(|node| node.api_key_env.as_deref().is_some_and(|k| k.trim().eq_ignore_ascii_case(env_k)))
                || config.resolve_env_secret_source(env_k).is_some()
            {
                ui.ctx.toast(Some(Icon::Warning), "This key name is in use. Choose a new one or clear the pasted key.");
                ui.spacing = old_spacing;
                return;
            }
            secret = Some(murmur_core::SecretString::new(state.new_node_secret_value.trim()));
            state.new_node_secret_value.clear();
            state.show_secret = false;
        }
        let protocol = protocol_from_idx(state.new_node_protocol_idx);
        state.node_action = Some(NodeEditAction::Add {
            name,
            url,
            ephemeral: state.new_node_ephemeral,
            api_key_env,
            secret,
            protocol,
        });
    }

    // Row 3: API Key input + Paste + Show/Hide + Save Key + Test Connection (wraps cleanly on narrow width)
    let row3_aw = ui.available_width();
    let paste_w = 54.0;
    let show_w = 48.0;
    let save_w = 72.0;
    let test_w = 54.0;
    let btns_w = paste_w + show_w + save_w + test_w + 24.0;
    let inline_key_w = row3_aw - btns_w;
    let draw_row3_buttons =
        |ui: &mut Ui, state: &mut ModelsSettingsState, pending_cmds: &mut Vec<ClientCommand>| {
            if rfc_action_button(ui, "Paste", Some(SEMANTIC_TEAL), paste_w, true, false) {
                if let Some(clip) = read_system_clipboard() {
                    let cleaned = clip.trim().to_string();
                    let n = cleaned.chars().count();
                    if n > 0 {
                        state.new_node_secret_value = cleaned;
                        ui.ctx
                            .toast(Some(Icon::Check), format!("Pasted key ({n} chars)"));
                    } else {
                        ui.ctx.toast(None, "Clipboard is empty");
                    }
                } else {
                    ui.ctx.toast(None, "Could not read clipboard");
                }
            }
            if rfc_action_button(
                ui,
                if state.show_secret { "Hide" } else { "Show" },
                None,
                show_w,
                !state.new_node_secret_value.is_empty(),
                state.show_secret,
            ) {
                state.show_secret = !state.show_secret;
            }
            let can_save_key = !state.new_node_api_key_env.trim().is_empty()
                && state.new_node_api_key_env.trim() != murmur_core::GCLOUD_ADC_ENV_MARKER
                && !state.new_node_secret_value.trim().is_empty();
            if rfc_action_button(
                ui,
                "Save Key",
                Some(DOT_OK),
                save_w,
                can_save_key,
                can_save_key,
            ) {
                pending_cmds.push(ClientCommand::SaveSecret {
                    env_key: state.new_node_api_key_env.trim().to_string(),
                    value: state.new_node_secret_value.trim().to_string(),
                });
                state.new_node_secret_value.clear();
                state.show_secret = false;
            }
            let valid_url = {
                let u = state.new_node_url.trim().to_ascii_lowercase();
                u.starts_with("http://") || u.starts_with("https://")
            };
            if rfc_action_button(
                ui,
                if live.provider_testing { "…" } else { "Test" },
                Some(SEMANTIC_TEAL),
                test_w,
                valid_url && !live.provider_testing,
                false,
            ) {
                pending_cmds.push(ClientCommand::TestProvider {
                    label: if state.new_node_name.trim().is_empty() {
                        "custom".to_string()
                    } else {
                        state.new_node_name.trim().to_string()
                    },
                    req: ProviderTestRequest {
                        url: state.new_node_url.trim().to_string(),
                        protocol: protocol_from_idx(state.new_node_protocol_idx),
                        api_key_env: (!state.new_node_api_key_env.trim().is_empty())
                            .then(|| state.new_node_api_key_env.trim().to_string()),
                        api_key_override: (!state.new_node_secret_value.trim().is_empty())
                            .then(|| state.new_node_secret_value.trim().to_string()),
                    },
                });
            }
        };

    if inline_key_w >= 118.0 {
        ui.horizontal(|ui| {
            ui.spacing = 6.0;
            let field = TextEdit::new(&mut state.new_node_secret_value)
                .hint("API key")
                .width(inline_key_w);
            if state.show_secret {
                ui.add(field);
            } else {
                ui.add(field.password());
            }
            draw_row3_buttons(ui, state, pending_cmds);
        });
    } else {
        let field = TextEdit::new(&mut state.new_node_secret_value)
            .hint("API key")
            .width(row3_aw);
        if state.show_secret {
            ui.add(field);
        } else {
            ui.add(field.password());
        }
        ui.horizontal(|ui| {
            ui.spacing = 6.0;
            draw_row3_buttons(ui, state, pending_cmds);
        });
    }
    if !state.new_node_secret_value.trim().is_empty() {
        draw_rfc_pill(
            ui,
            &mask_key_preview(&state.new_node_secret_value),
            Some(DOT_OK),
            true,
        );
    }

    let name = state.new_node_name.trim();
    draw_test_result(ui, live, if name.is_empty() { "custom" } else { name });

    ui.spacing = old_spacing;
}

fn draw_test_result(ui: &mut Ui, live: &LiveDataState, name: &str) {
    if let Some((ref label, ref res)) = live.provider_test_result
        && label == name
    {
        let msg = if res.ok {
            format!(
                "{label}: ONLINE · {:.0}ms · {} model{}",
                res.latency_ms,
                res.models_count,
                if res.models_count == 1 { "" } else { "s" }
            )
        } else {
            format!(
                "{label}: {}",
                res.error.as_deref().unwrap_or("connection failed")
            )
        };
        if res.ok {
            draw_rfc_pill(ui, &truncate_chars(&msg, 56), Some(DOT_OK), true);
        } else {
            ui.styled_text(&msg, TextStyle::new(12.0), DOT_BAD);
        }
    }
}

const PROTOCOL_LABELS: [&str; 3] = ["OpenAI", "Anthropic", "Gemini"];

fn measure_protocol_selector_width(ui: &mut Ui) -> f32 {
    let st = TextStyle::new(10.5).weight(Weight::Semibold);
    let pad_outer = 2.0;
    let gap = 2.0;
    let mut total = pad_outer * 2.0;
    for (idx, label) in PROTOCOL_LABELS.iter().enumerate() {
        let lay = ui.layout_text(label, &st);
        total += lay.size.x + 12.0;
        if idx + 1 < PROTOCOL_LABELS.len() {
            total += gap;
        }
    }
    total
}

fn draw_protocol_selector(ui: &mut Ui, selected: &mut usize) {
    let pad_outer = 2.0;
    let gap = 2.0;
    let bar_h = 28.0;
    let btn_h = bar_h - pad_outer * 2.0;
    let active_st = TextStyle::new(10.5).weight(Weight::Semibold);
    let inactive_st = TextStyle::new(10.5).weight(Weight::Medium);
    let cur = (*selected).min(PROTOCOL_LABELS.len() - 1);
    *selected = cur;

    let mut items = Vec::with_capacity(PROTOCOL_LABELS.len());
    let mut total_w = pad_outer * 2.0;
    for (idx, label) in PROTOCOL_LABELS.iter().enumerate() {
        let is_active = cur == idx;
        let lay = ui.layout_text(label, if is_active { &active_st } else { &inactive_st });
        let measure_lay = ui.layout_text(label, &active_st);
        let bw = measure_lay.size.x + 12.0;
        total_w += bw;
        if idx + 1 < PROTOCOL_LABELS.len() {
            total_w += gap;
        }
        items.push((idx, lay, bw));
    }

    let container = ui.allocate(vec2(total_w, bar_h));
    {
        let mut p = ui.painter();
        p.fill(container, Corner::Radius(7.0), BG_BLACK);
        p.stroke(container, Corner::Radius(7.0), 1.0, BORDER);
    }

    let mut x = container.min.x + pad_outer;
    let y = container.min.y + pad_outer;
    for (idx, lay, bw) in items {
        let btn_rect = rect(x, y, bw, btn_h);
        let id = ui.make_id(("node_proto_seg", idx));
        let resp = ui.interact(id, btn_rect, Sense::Click);
        if resp.hovered {
            ui.ctx.cursor = Cursor::Pointer;
        }
        if resp.clicked() {
            *selected = idx;
        }
        let is_active = *selected == idx;
        let tip = match idx {
            1 => "Native Anthropic Messages API (/v1/messages)",
            2 => "Native Google Gemini API (/v1beta/models)",
            _ => "OpenAI-compatible API (/v1/chat/completions)",
        };
        let _ = resp.on_hover_text(ui, tip);

        let mut p = ui.painter();
        let corner = Corner::Radius(5.0);
        if is_active {
            let stroke = match idx {
                1 => SEMANTIC_AMBER.alpha(0.65),
                2 => SEMANTIC_PURPLE.alpha(0.65),
                _ => BORDER_STRONG,
            };
            p.fill(btn_rect, corner, BG_ACTIVE);
            p.stroke(btn_rect, corner, 1.0, stroke);
        } else if resp.hovered {
            p.fill(btn_rect, corner, Color::white(0.05));
        }
        let fg = if is_active || resp.hovered {
            TEXT_PRIMARY
        } else {
            TEXT_SECONDARY
        };
        p.text_centered(btn_rect, &lay, fg, 1.0);
        x += bw + gap;
    }
}

fn find_coding_eval<'a>(
    evals: &'a [CodingEvalSummary],
    model_id: &str,
    upstream_id: &str,
) -> Option<&'a CodingEvalSummary> {
    let key_id = canonical_model_key(model_id);
    let key_up = canonical_model_key(upstream_id);
    evals.iter().find(|e| {
        let ek = canonical_model_key(&e.model_id);
        (!key_id.is_empty() && ek == key_id) || (!key_up.is_empty() && ek == key_up)
    })
}

/// The switch for agent control. It needs the key, so that no other program can turn it on.
fn draw_agent_control_card(
    ui: &mut Ui,
    token: &mut TokenField,
    agents: &AgentsState,
    pending_cmds: &mut Vec<ClientCommand>,
) {
    let caption = |ui: &mut Ui, text: &str, color| {
        ui.space(4.0);
        ui.styled_text(text, TextStyle::new(11.0), color);
    };
    if agents.can_sign_in() {
        let known = SecretString::new(String::new());
        pending_cmds.push(ClientCommand::Agent(AgentCommand::SignIn(known)));
    }
    rfc_section(ui, "Agent Control", |ui| {
        if agents.access == Access::In {
            let on = agents.switching.unwrap_or(agents.on);
            draw_setting_control_row(
                ui,
                "agent_control_row",
                Icon::User,
                if on { DOT_OK } else { TEXT_SECONDARY },
                "Start and Control Agents",
                56.0,
                |ui| {
                    let mut wanted = on;
                    ui.add_enabled(agents.switching.is_none() && !agents.lost, |ui| {
                        ui.add(Toggle::new(&mut wanted));
                    });
                    if wanted != on {
                        pending_cmds.push(ClientCommand::Agent(AgentCommand::Switch(wanted)));
                    }
                },
            );
            match agents.agents.iter().filter(|agent| !agent.ended).count() {
                0 => caption(ui, "In Swarm, open Chat and select an installed ACP adapter and project folder.", TEXT_MUTED),
                1 => caption(ui, "Turning this off ends the agent that is running.", DOT_WARN),
                n => caption(ui, &format!("Turning this off ends the {n} agents that are running."), DOT_WARN),
            }
        } else {
            caption(ui, crate::agents::KEY_HELP, TEXT_MUTED);
            ui.space(6.0);
            ui.horizontal(|ui| {
                ui.spacing = 8.0;
                let width = (ui.available_width() - 100.0).max(100.0);
                ui.add(TextEdit::new(&mut token.0).hint("Agent key").width(width).password());
                let checking = agents.access == Access::Checking;
                let label = if checking { "Checking…" } else { "Use key" };
                let ready = !checking && !token.0.trim().is_empty();
                if rfc_action_button(ui, label, None, 92.0, ready, ready) {
                    let token = SecretString::new(std::mem::take(&mut token.0).trim());
                    pending_cmds.push(ClientCommand::Agent(AgentCommand::SignIn(token)));
                }
            });
        }
        caption(ui, "For activity from an external terminal or editor, see Providers → Agent activity.", TEXT_MUTED);
        if agents.lost {
            caption(ui, "murmurd does not answer. Trying again…", DOT_BAD);
        } else if let Some(error) = &agents.error {
            caption(ui, error, DOT_BAD);
        }
    });
}

fn draw_diagnostics_card(ui: &mut Ui, state: &mut ModelsSettingsState, demo_running: bool) {
    rfc_section(ui, "Diagnostics", |ui| {
        let btn_label = if demo_running {
            "Stop Test Pulse"
        } else {
            "Run Test Pulse"
        };
        let btn_dot = if demo_running { DOT_BAD } else { SEMANTIC_TEAL };
        draw_setting_control_row(
            ui,
            "diagnostics_test_pulse_row",
            Icon::Flash,
            btn_dot,
            "Swarm Test Pulse",
            142.0,
            |ui| {
                if rfc_action_button(ui, btn_label, Some(btn_dot), 138.0, true, !demo_running) {
                    state.test_pulse_requested = true;
                }
            },
        );
        ui.space(4.0);
        ui.styled_text(
            "Triggers a synthetic multi-node burst on the Swarm canvas to verify live layout and animations.",
            TextStyle::new(11.0),
            TEXT_MUTED,
        );
    });
}

fn draw_subscriptions_card(ui: &mut Ui, subscriptions: &[SubscriptionBridgeStatus]) {
    rfc_card(ui, |ui| {
        ui.horizontal(|ui| {
            ui.styled_text(
                "Subscriptions (Official CLI)",
                TextStyle::new(13.5).weight(Weight::Semibold),
                TEXT_PRIMARY,
            );
            ui.space(6.0);
            let logged = subscriptions.iter().filter(|s| s.logged_in).count();
            let badge = format!("{logged}/{} signed in", subscriptions.len().max(2));
            draw_rfc_pill(
                ui,
                &badge,
                Some(if logged > 0 { DOT_OK } else { DOT_IDLE }),
                logged > 0,
            );
        });
        ui.space(2.0);
        ui.styled_text(
            "Use your existing Claude Pro/Max or ChatGPT Plus/Pro CLI login with zero API key billing.",
            TextStyle::new(11.0),
            TEXT_MUTED,
        );
        ui.space(6.0);

        if subscriptions.is_empty() {
            ui.styled_text(
                "No subscription CLI bridges reported by the daemon yet.",
                TextStyle::new(11.5),
                TEXT_SECONDARY,
            );
            return;
        }

        for (idx, sub) in subscriptions.iter().enumerate() {
            if idx > 0 {
                draw_rfc_divider(ui);
                ui.space(6.0);
            }
            let (status_txt, status_dot, status_strong) = if sub.logged_in {
                ("Logged in", DOT_OK, true)
            } else if sub.installed {
                ("Installed", SEMANTIC_AMBER, false)
            } else {
                ("Not installed", DOT_IDLE, false)
            };
            ui.horizontal(|ui| {
                ui.styled_text(
                    &sub.display_name,
                    TextStyle::new(12.5).weight(Weight::Semibold),
                    TEXT_PRIMARY,
                );
                ui.space(6.0);
                draw_rfc_pill(ui, status_txt, Some(status_dot), status_strong);
                if let Some(ref hint) = sub.account_hint
                    && !hint.trim().is_empty()
                {
                    ui.space(6.0);
                    ui.styled_text(hint, TextStyle::new(10.5).mono(), TEXT_MUTED);
                }
            });
            ui.space(3.0);
            let models_txt = if sub.default_models.is_empty() {
                "Uses the CLI's active signed-in default model".to_string()
            } else {
                format!("CLI model aliases: {}", sub.default_models.join(", "))
            };
            ui.styled_text(&models_txt, TextStyle::new(11.0), TEXT_SECONDARY);
            ui.space(5.0);
            ui.horizontal(|ui| {
                if rfc_action_button(ui, "Install Docs", None, 98.0, true, false) {
                    open_https_url(&sub.install_url);
                }
                ui.space(6.0);
                if rfc_action_button(ui, "Copy Login Cmd", Some(SEMANTIC_TEAL), 124.0, true, true) {
                    ui.ctx.copy_text(sub.login_command.clone());
                    ui.ctx.toast(
                        Some(Icon::Copy),
                        format!("Copied: {}", sub.login_command),
                    );
                }
            });
            ui.space(4.0);
        }
    });
}

/// URL suffixes differ from the harness API identifiers for Claude and Kimi.
fn hook_setup(kind: HarnessKind) -> (&'static str, &'static str) {
    match kind {
        HarnessKind::Antigravity => ("antigravity", "Check murmur-telemetry in ~/.gemini/config/hooks.json and reopen the agent."),
        HarnessKind::ClaudeCode => ("claude-code", "Open /hooks in Claude Code to review ~/.claude/settings.json. Restart if needed."),
        HarnessKind::KimiCli => ("kimi", "Review the Murmur hooks in ~/.kimi-code/config.toml (legacy ~/.kimi/config.toml) and reopen Kimi."),
        HarnessKind::Codex => ("codex", "Review ~/.codex/hooks.json in Codex with /hooks. Trust only the entries you reviewed."),
        HarnessKind::Cursor => ("cursor", "Reload the window and review ~/.cursor/hooks.json in Cursor Settings."),
        HarnessKind::Hermes => ("hermes", "Setup needs system Python 3 with PyYAML. Review ~/.hermes/config.yaml and the prompts when Hermes restarts."),
    }
}

fn hook_request(harness: HarnessKind) -> HarnessConnectRequest {
    HarnessConnectRequest { harness, enable_hooks: true, retire_legacy_local_orch: false }
}

fn hook_config_label(h: &HarnessStatus) -> &'static str {
    match (h.hooks_configured, h.mcp_configured) {
        (true, true) => "MCP + hooks found",
        (true, false) => "MCP missing",
        (false, true) => "Hooks missing",
        (false, false) => "MCP + hooks missing",
    }
}

const GENERIC_HOOK_BODY: &str = r#"{"orchestrator":"MyAgent","session_id":"SESSION_ID","workspace":"PROJECT","event":"tool_start","task":"Read"}"#;

fn copy_hook(ui: &mut Ui, label: &str, text: &str) {
    if rfc_action_button(ui, label, None, 90.0, true, false) {
        ui.ctx.copy_text(text.to_string());
        ui.ctx.toast(Some(Icon::Copy), "Copied to clipboard".to_string());
    }
}

fn draw_agent_activity(
    ui: &mut Ui,
    live: &LiveDataState,
    gateway_base_url: &str,
    pending_cmds: &mut Vec<ClientCommand>,
) {
    let base = gateway_base_url.trim_end_matches('/');
    let caption = |ui: &mut Ui, text: &str, color| {
        ui.styled_text(text, TextStyle::new(11.0), color);
    };
    rfc_section(ui, "Agent activity", |ui| {
        caption(ui, "Choose Configure to write MCP and hook settings on the daemon’s machine. Hooks can forward prompts and tool data.", TEXT_SECONDARY);
        caption(ui, "Status reflects configuration files only. Review hooks in the agent, then ask it to read a file and watch Swarm.", TEXT_MUTED);
        if live.harnesses.is_empty() {
            caption(ui, "Native hook status unavailable. Check your connection to murmurd.", DOT_WARN);
        }
        for h in &live.harnesses {
            ui.space(6.0);
            draw_rfc_divider(ui);
            let (route, next) = hook_setup(h.kind);
            let configured = h.hooks_configured && h.mcp_configured;
            let color = if !h.installed { DOT_IDLE } else if configured { SEMANTIC_TEAL } else { DOT_WARN };
            let label = hook_config_label(h);
            let wide = ui.available_width() >= 540.0;
            let actions = |ui: &mut Ui| {
                ui.spacing = 8.0;
                if wide {
                    draw_rfc_pill(ui, label, Some(color), false);
                }
                copy_hook(ui, "Copy URL", &format!("{base}/api/v1/hooks/{route}"));
                let button = if configured { "Reconfigure" } else { "Configure" };
                if rfc_action_button(ui, button, None, 102.0, true, h.installed && !configured) {
                    pending_cmds.push(ClientCommand::ConnectHarness(hook_request(h.kind)));
                }
            };
            if ui.available_width() < 365.0 {
                caption(ui, &h.display_name, TEXT_PRIMARY);
                ui.horizontal(actions);
            } else {
                draw_setting_control_row(
                    ui, &format!("hooks_{}", h.kind.as_str()), Icon::Link, color,
                    &h.display_name, if wide { 370.0 } else { 200.0 }, actions,
                );
            }
            if !wide {
                caption(ui, label, color);
            }
            if !h.installed {
                caption(ui, "App not detected. Check the installation on the daemon’s machine.", TEXT_MUTED);
            }
            let hint = if h.detail.trim().is_empty() { next } else { h.detail.as_str() };
            caption(ui, hint, TEXT_SECONDARY);
        }
        if let Some(msg) = live.harness_connect_msg.as_deref().filter(|msg| !msg.trim().is_empty()) {
            ui.space(4.0);
            caption(ui, msg, TEXT_SECONDARY);
        }
        ui.space(6.0);
        draw_rfc_divider(ui);
        ui.space(6.0);
        ui.styled_text("ACP agents", TextStyle::new(12.0).weight(Weight::Semibold), TEXT_PRIMARY);
        caption(ui, "Enable Agent Control in Models. In Swarm → Chat, select an installed adapter and the project folder. Use All for installation hints.", TEXT_SECONDARY);
        let adapters = live.agents.harnesses.iter().filter(|h| h.installed)
            .map(|h| h.name.as_str()).collect::<Vec<_>>();
        if !adapters.is_empty() {
            caption(ui, &format!("Detected or configured · {}", adapters.join(", ")), SEMANTIC_TEAL);
        }
        caption(ui, "For another local ACP agent, set custom_acp_command in Murmur’s config.toml, restart murmurd and choose Custom ACP.", TEXT_MUTED);
        ui.space(6.0);
        draw_rfc_divider(ui);
        ui.space(6.0);
        ui.styled_text("Other apps and scripts", TextStyle::new(12.0).weight(Weight::Semibold), TEXT_PRIMARY);
        caption(ui, "POST JSON from a real event handler. Replace the sample agent, session, workspace and tool. Use stop when the turn ends. Omit private data.", TEXT_SECONDARY);
        let url = format!("{base}/api/v1/hooks/generic");
        ui.styled_text(&url, TextStyle::new(11.0).mono(), TEXT_MUTED);
        ui.horizontal(|ui| {
            ui.spacing = 8.0;
            copy_hook(ui, "Copy URL", &url);
            copy_hook(ui, "Copy JSON", GENERIC_HOOK_BODY);
        });
    });
}

fn draw_sdk_connect_section(
    ui: &mut Ui,
    state: &mut ModelsSettingsState,
    gateway_base_url: &str,
    snippets: &[SdkConnectSnippet],
) {
    rfc_card(ui, |ui| {
        let avail_w = ui.available_width();
        let hdr_r = ui.allocate(vec2(avail_w, 32.0));
        {
            let title_st = TextStyle::new(13.5).weight(Weight::Semibold);
            let title_lay = ui.layout_text("Connect Apps & SDKs", &title_st);
            let gw_st = TextStyle::new(10.5).weight(Weight::Medium).mono();
            let gw_lay = ui.layout_text(gateway_base_url, &gw_st);
            let gw_w = gw_lay.size.x + 26.0;

            let mut p = ui.painter();
            let b = Rect::from_center_size(
                vec2(hdr_r.min.x + 14.0, hdr_r.center().y),
                Vec2::splat(26.0),
            );
            p.fill(b, 6.0, BG_ELEVATED);
            p.stroke(b, 6.0, 1.0, BORDER);
            p.icon(b.center(), 15.0, Icon::Keyboard, SEMANTIC_TEAL);
            p.text(
                vec2(hdr_r.min.x + 38.0, hdr_r.center().y - title_lay.size.y * 0.5),
                &title_lay,
                TEXT_PRIMARY,
            );
            if hdr_r.min.x + 38.0 + title_lay.size.x + 14.0 + gw_w <= hdr_r.max.x {
                let pr = Rect::from_min_size(
                    vec2(hdr_r.max.x - gw_w, hdr_r.center().y - 10.5),
                    vec2(gw_w, 21.0),
                );
                draw_rfc_pill_at(&mut p, pr, &gw_lay, Some(DOT_OK), false);
            }
        }

        ui.styled_text(
            "Point Claude Code, OpenAI/Codex, Google GenAI, OpenTelemetry/Phoenix, or any custom orchestrator at your local gateway.",
            TextStyle::new(11.0),
            TEXT_MUTED,
        );
        ui.space(4.0);
        draw_rfc_divider(ui);

        let old_spacing = ui.spacing;
        ui.spacing = 0.0;

        for (idx, snippet) in snippets.iter().enumerate() {
            ui.space(7.0);
            let total_w = ui.available_width().max(240.0);

            // Line 1: SDK name left + supported protocol path pill right
            let name_st = TextStyle::new(12.0).weight(Weight::Semibold);
            let proto_st = TextStyle::new(10.0).weight(Weight::Medium).mono();
            let proto_raw_lay = ui.layout_text(&snippet.protocol, &proto_st);
            let max_proto_w = (total_w * 0.52).max(120.0);
            let proto_lay = if proto_raw_lay.size.x + 16.0 > max_proto_w {
                let max_chars = ((max_proto_w - 16.0) / 6.2).max(14.0) as usize;
                ui.layout_text(&truncate_chars(&snippet.protocol, max_chars), &proto_st)
            } else {
                proto_raw_lay
            };
            let proto_w = (proto_lay.size.x + 16.0).min(max_proto_w);

            let max_name_w = (total_w - proto_w - 26.0).max(80.0);
            let name_raw_lay = ui.layout_text(&snippet.name, &name_st);
            let name_lay = if name_raw_lay.size.x > max_name_w {
                let max_chars = (max_name_w / 6.8).max(12.0) as usize;
                ui.layout_text(&truncate_chars(&snippet.name, max_chars), &name_st)
            } else {
                name_raw_lay
            };

            let top_r = ui.allocate(vec2(total_w, 22.0));
            {
                let mut p = ui.painter();
                let cy = top_r.center().y;
                p.fill(
                    Rect::from_center_size(vec2(top_r.min.x + 5.0, cy), Vec2::splat(6.0)),
                    Corner::Capsule,
                    sdk_accent_color(&snippet.name),
                );
                p.text(
                    vec2(top_r.min.x + 15.0, cy - name_lay.size.y * 0.5),
                    &name_lay,
                    TEXT_PRIMARY,
                );
                let pill_r = Rect::from_min_size(
                    vec2(top_r.max.x - proto_w, cy - 10.0),
                    vec2(proto_w, 20.0),
                );
                draw_rfc_pill_at(&mut p, pill_r, &proto_lay, None, false);
            }

            ui.space(4.0);

            // Line 2: recessed dark OLED monospace snippet bar + Copy button
            let copy_w = 74.0;
            let gap = 8.0;
            let code_w = (total_w - copy_w - gap).max(120.0);
            let code_st = TextStyle::new(10.5).mono().wrap((code_w - 20.0).max(80.0));
            let code_lay = ui.layout_text(&snippet.env_hint, &code_st);
            let bar_h = (code_lay.size.y + 12.0).max(28.0);

            let bar_r = ui.allocate(vec2(total_w, bar_h));
            let code_rect = Rect::from_min_size(bar_r.min, vec2(code_w, bar_h));
            let copy_rect = Rect::from_min_size(
                vec2(bar_r.max.x - copy_w, bar_r.center().y - 14.0),
                vec2(copy_w, 28.0),
            );

            let code_id = ui.make_id(("sdk_code", idx));
            let code_resp = ui.interact(code_id, code_rect, Sense::Click);
            if code_resp.hovered {
                ui.ctx.cursor = Cursor::Pointer;
            }
            let copy_id = ui.make_id(("sdk_copy", idx));
            let copy_resp = ui.interact(copy_id, copy_rect, Sense::Click);
            if copy_resp.hovered {
                ui.ctx.cursor = Cursor::Pointer;
            }

            let is_copied = state.copied_sdk_idx == Some(idx);
            let copy_lbl_st = TextStyle::new(10.5).weight(Weight::Medium);
            let copy_lay = ui.layout_text(if is_copied { "Copied" } else { "Copy" }, &copy_lbl_st);

            {
                let mut p = ui.painter();
                // Monospace code bar
                p.fill(code_rect, 6.0, BG_CODE);
                p.stroke(
                    code_rect,
                    6.0,
                    1.0,
                    if code_resp.hovered {
                        BORDER_STRONG
                    } else {
                        BORDER_SUBTLE
                    },
                );
                p.text(
                    vec2(code_rect.min.x + 10.0, code_rect.center().y - code_lay.size.y * 0.5),
                    &code_lay,
                    TEXT_PRIMARY.alpha(0.92),
                );

                // Copy button
                let c_bg = if is_copied || copy_resp.hovered {
                    BG_ACTIVE
                } else {
                    BG_ELEVATED
                };
                let c_border = if is_copied {
                    DOT_OK.alpha(0.65)
                } else if copy_resp.hovered {
                    BORDER_STRONG
                } else {
                    BORDER
                };
                let c_fg = if is_copied || copy_resp.hovered {
                    TEXT_PRIMARY
                } else {
                    TEXT_SECONDARY
                };
                p.fill(copy_rect, 6.0, c_bg);
                p.stroke(copy_rect, 6.0, 1.0, c_border);

                let icon_w = 12.0;
                let inner_w = icon_w + 5.0 + copy_lay.size.x;
                let sx = copy_rect.center().x - inner_w * 0.5;
                let cy = copy_rect.center().y;
                p.icon(
                    vec2(sx + icon_w * 0.5, cy),
                    12.0,
                    if is_copied { Icon::Check } else { Icon::Copy },
                    if is_copied { DOT_OK } else { c_fg },
                );
                p.text(vec2(sx + icon_w + 5.0, cy - copy_lay.size.y * 0.5), &copy_lay, c_fg);
            }

            let tip = format!("Click to copy: {}", truncate_chars(&snippet.env_hint, 68));
            let _ = code_resp.on_hover_text(ui, &tip);
            let _ = copy_resp.on_hover_text(ui, "Copy snippet to clipboard");

            if copy_resp.clicked() || code_resp.clicked() {
                ui.ctx.copy_text(snippet.env_hint.clone());
                ui.ctx
                    .toast(Some(Icon::Copy), format!("Copied {} snippet", snippet.name));
                state.copied_sdk_idx = Some(idx);
            }

            ui.space(8.0);
            if idx + 1 < snippets.len() {
                draw_rfc_divider(ui);
            }
        }

        ui.spacing = old_spacing;
    });
}

fn protocol_from_idx(idx: usize) -> RemoteProtocol {
    match idx {
        1 => RemoteProtocol::Anthropic,
        2 => RemoteProtocol::Gemini,
        _ => RemoteProtocol::OpenAi,
    }
}

fn protocol_to_idx(protocol: RemoteProtocol) -> usize {
    match protocol {
        RemoteProtocol::OpenAi => 0,
        RemoteProtocol::Anthropic => 1,
        RemoteProtocol::Gemini => 2,
    }
}

fn sdk_accent_color(name: &str) -> Color {
    let lower = name.to_ascii_lowercase();
    if lower.contains("anthropic") || lower.contains("claude") {
        SEMANTIC_AMBER
    } else if lower.contains("openai") || lower.contains("codex") {
        DOT_OK
    } else if lower.contains("gemini") || lower.contains("genai") || lower.contains("google") {
        SEMANTIC_PURPLE
    } else if lower.contains("telemetry") || lower.contains("phoenix") {
        SEMANTIC_TEAL
    } else {
        DOT_LIVE
    }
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

fn rfc_section(ui: &mut Ui, title: &str, f: impl FnOnce(&mut Ui)) {
    rfc_card(ui, |ui| {
        ui.styled_text(
            title,
            TextStyle::new(13.5).weight(Weight::Semibold),
            TEXT_PRIMARY,
        );
        ui.space(2.0);
        f(ui);
    });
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
    let st = TextStyle::new(11.5).weight(if primary {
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

fn format_remote_node_status(rn: &RemoteNodeStatus) -> (String, Color, bool) {
    let mut label = rn.health_label().to_owned();
    if rn.online {
        if rn.latency_ms.is_finite() && rn.latency_ms > 0.0 {
            label.push_str(&format!(" · {:.0}ms", rn.latency_ms));
        }
        let n = rn.models.len();
        label.push_str(&format!(" · {n} model{}", if n == 1 { "" } else { "s" }));
    }
    (label, remote_health_color(rn), rn.online && !rn.models.is_empty())
}

fn fit_rank(status: MemoryFitStatus) -> u8 {
    match status {
        MemoryFitStatus::Loaded => 0,
        MemoryFitStatus::Fits => 1,
        MemoryFitStatus::Tight => 2,
        MemoryFitStatus::UnloadFirst => 3,
        MemoryFitStatus::Unknown => 4,
    }
}

#[cfg(test)]
mod tests {
    use rust_glass::input::Event;

    use super::*;

    #[test]
    fn ephemeral_health_requires_an_actual_check_and_models() {
        let mut node: RemoteNodeStatus = serde_json::from_value(serde_json::json!({
            "name": "box", "url": "http://example.invalid", "ephemeral": true, "online": false,
        })).unwrap();
        assert_eq!(format_remote_node_status(&node), ("Unknown".into(), DOT_IDLE, false));
        node.checked_at_ms = Some(9_000);
        node.last_success_ms = Some(5_000);
        node.consecutive_failures = 1;
        assert_eq!(format_remote_node_status(&node), ("Unconfirmed".into(), DOT_WARN, false));
        assert_eq!(remote_probe_summary(&node, 10_000), "Last success 5s ago · 1 failed check");
        node.consecutive_failures = 2;
        assert_eq!(format_remote_node_status(&node), ("Offline".into(), DOT_BAD, false));
        assert!(remote_probe_summary(&node, 10_000).contains("2 failed checks"));
        node.online = true;
        node.consecutive_failures = 0;
        assert_eq!(format_remote_node_status(&node), ("Online · 0 models".into(), DOT_WARN, false));
        node.models.push("model".into());
        assert_eq!(format_remote_node_status(&node), ("Online · 1 model".into(), DOT_OK, true));
    }

    #[test]
    fn activity_setup_targets_native_routes_and_preserves_other_integrations() {
        let routes = HarnessKind::ALL.map(|kind| {
            let req = hook_request(kind);
            assert_eq!(req.harness, kind);
            assert!(req.enable_hooks && !req.retire_legacy_local_orch);
            let (route, hint) = hook_setup(kind);
            assert!(!hint.is_empty());
            route
        });
        assert_eq!(routes, ["antigravity", "claude-code", "kimi", "codex", "cursor", "hermes"]);
        let body: serde_json::Value = serde_json::from_str(GENERIC_HOOK_BODY).unwrap();
        assert_eq!(body["event"], "tool_start");
        for field in ["orchestrator", "session_id", "workspace", "task"] {
            assert!(body[field].is_string());
        }
    }

    #[test]
    fn default_state_and_protocol_index_roundtrip() {
        let state = ModelsSettingsState::default();
        assert!(state.new_node_api_key_env.is_empty());
        assert_eq!(state.new_node_protocol_idx, 0);
        assert_eq!(state.copied_sdk_idx, None);

        for proto in [
            RemoteProtocol::OpenAi,
            RemoteProtocol::Anthropic,
            RemoteProtocol::Gemini,
        ] {
            assert_eq!(protocol_from_idx(protocol_to_idx(proto)), proto);
        }
        assert_eq!(protocol_from_idx(99), RemoteProtocol::OpenAi);
    }

    /// Clicks all over the card and returns what was sent.
    fn click_agent_card(token: &mut TokenField, agents: &AgentsState) -> Vec<ClientCommand> {
        let mut ctx = Context::new();
        let (mut sent, mut time) = (Vec::new(), 0.0);
        let mut frame = |events: &[Event]| {
            time += 0.05;
            ctx.begin_frame(vec2(600.0, 300.0), 1.0, time, events);
            region(&mut ctx, "page", rect(0.0, 0.0, 600.0, 300.0), |ui| {
                draw_agent_control_card(ui, token, agents, &mut sent);
            });
            ctx.end_frame();
        };
        frame(&[]);
        for y in (10..200).step_by(10) {
            for x in [540.0, 560.0] {
                frame(&[Event::PointerMoved(vec2(x, y as f32))]);
                frame(&[Event::PointerDown]);
                frame(&[Event::PointerUp]);
            }
        }
        sent
    }

    #[test]
    fn the_agent_switch_needs_the_key() {
        let mut agents = AgentsState::default();
        let sent = click_agent_card(&mut TokenField::default(), &agents);
        let tries_known_key = |command: &ClientCommand| {
            matches!(command, ClientCommand::Agent(AgentCommand::SignIn(key)) if key.expose().is_empty())
        };
        assert!(!sent.is_empty() && sent.iter().all(tries_known_key));
        agents.needs_key = true;
        assert!(click_agent_card(&mut TokenField::default(), &agents).is_empty());

        let mut token = TokenField(" secret ".into());
        assert!(!format!("{token:?}").contains("secret"));
        let sent = click_agent_card(&mut token, &agents);
        let [ClientCommand::Agent(AgentCommand::SignIn(secret))] = &sent[..] else { panic!("{sent:?}") };
        assert!(secret.expose() == "secret" && token.0.is_empty());

        agents.access = Access::In;
        let sent = click_agent_card(&mut token, &agents);
        assert!(!sent.is_empty());
        for command in &sent {
            assert!(matches!(command, ClientCommand::Agent(AgentCommand::Switch(true))), "{command:?}");
        }
        agents.switching = Some(true);
        assert!(click_agent_card(&mut token, &agents).is_empty());
    }
}
