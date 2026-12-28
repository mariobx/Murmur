//! Local project registrations for vendor-managed profiles and named API connections.
use super::*;
use murmur_core::{ACCOUNT_VENDORS as VENDORS, AgentAccount, ApiAccount};

type Accounts = (Vec<AgentAccount>, Vec<ApiAccount>);

#[derive(Clone, Debug, Default)]
pub(super) struct AccountSettings {
    loaded: Option<Result<Accounts, String>>,
    mode: usize,
    connection: String,
    model: String,
    filter: String,
    expanded: bool,
    adding: bool,
    vendor: usize,
    name: String,
    home: String,
    project: String,
    error: Option<String>,
}

impl AccountSettings {
    fn reload(&mut self) {
        self.loaded = Some(AgentAccount::load().and_then(|native| {
            ApiAccount::load().map(|api| (native, api))
        }));
        self.error = None;
    }

    fn draft(&self) -> AgentAccount {
        AgentAccount {
            vendor: VENDORS[self.vendor].0.into(),
            name: self.name.trim().into(),
            home: self.home.trim().into(),
            project: self.project.trim().into(),
        }
    }

    fn api_draft(&self) -> ApiAccount {
        ApiAccount {
            connection: self.connection.clone(),
            name: self.name.trim().into(),
            project: self.project.trim().into(),
            model: self.model.trim().into(),
        }
    }

    fn clear_identity(&mut self) {
        self.name.clear();
        self.home.clear();
        self.connection.clear();
        self.model.clear();
        self.error = None;
    }

    fn finish_add(&mut self) {
        self.adding = false;
        self.clear_identity();
        self.filter.clear();
        // Keep vendor and project selected for the next account.
        self.expanded = true;
    }
}

pub(super) fn show(
    ui: &mut Ui,
    brands: &BrandTextureAtlas,
    state: &mut AccountSettings,
    config: &AppConfig,
    snapshot: Option<&DashboardSnapshot>,
) {
    if state.loaded.is_none() {
        state.reload();
    }
    rfc_card(ui, |ui| {
        let count = match &state.loaded {
            Some(Ok((agents, api))) => agents.len() + api.len(),
            _ => 0,
        };
        ui.horizontal(|ui| {
            ui.spacing = 6.0;
            ui.styled_text(
                "Agent accounts",
                TextStyle::new(13.5).weight(Weight::Semibold),
                TEXT_PRIMARY,
            );
            if !state.adding
                && rfc_action_button(ui, "Add account", Some(SEMANTIC_TEAL), 110.0, true, true)
            {
                state.reload();
                state.adding = true;
            }
            if count > 0 {
                let label = if state.expanded { "Hide".into() } else { format!("Manage ({count})") };
                if rfc_action_button(ui, &label, None, 100.0, true, false) {
                    state.expanded = !state.expanded;
                }
            }
            if rfc_action_button(ui, "Refresh", None, 70.0, true, false) {
                state.reload();
            }
        });
        ui.styled_text(
            "Your chat leads the work. Enable other accounts per project on this machine.",
            TextStyle::new(11.5).wrap(ui.available_width()),
            TEXT_SECONDARY,
        );
        if let Some(Err(error)) = &state.loaded {
            ui.styled_text(error, TextStyle::new(11.5), DOT_BAD);
            return;
        }
        if state.adding {
            draw_rfc_divider(ui);
            draw_form(ui, state, config, snapshot);
        }
        if let Some(error) = &state.error {
            ui.styled_text(error, TextStyle::new(11.5), DOT_BAD);
        }
        if state.expanded && count > 0 && let Some(Ok((agents, api))) = &state.loaded {
            draw_rfc_divider(ui);
            if count > 5 {
                ui.add(TextEdit::new(&mut state.filter).hint("Find accounts, vendors or projects")
                    .width(ui.available_width().min(460.0)));
            } else {
                state.filter.clear();
            }
            let query = state.filter.trim().to_lowercase();
            let mut removal = None;
            let mut rows = |ui: &mut Ui| {
                let mut shown = 0;
                for account in agents {
                    let title = VENDORS.iter().find(|v| v.0 == account.vendor)
                        .map(|v| v.1).unwrap_or(&account.vendor);
                    let label = format!("{title} · {}", account.name);
                    let folder = account.project.display().to_string();
                    if !format!("{label} {folder}").to_lowercase().contains(&query) {
                        continue;
                    }
                    shown += 1;
                    if draw_account(ui, brands, &account.vendor, &label, &folder,
                        &format!("Profile   {}", account.home.display())) {
                        removal = Some(account.remove());
                    }
                }
                for account in api {
                    let label = format!("{} · {} · API", account.connection, account.name);
                    let folder = account.project.display().to_string();
                    if !format!("{label} {folder} {}", account.model)
                        .to_lowercase()
                        .contains(&query)
                    {
                        continue;
                    }
                    shown += 1;
                    if draw_account(ui, brands, &account.connection, &label, &folder,
                        &format!("Model   {}", account.model)) {
                        removal = Some(account.remove());
                    }
                }
                if shown == 0 {
                    ui.styled_text("No matching accounts.", TextStyle::new(11.5), TEXT_MUTED);
                }
            };
            if count > 5 {
                ScrollArea::new().id("project_accounts").height(270.0).show(ui, rows);
            } else {
                rows(ui);
            }
            ui.styled_text(
                "Removing a registration keeps its vendor login and API connection intact.",
                TextStyle::new(11.0).wrap(ui.available_width()), TEXT_MUTED,
            );
            if let Some(result) = removal {
                match result {
                    Ok(()) => state.reload(),
                    Err(error) => state.error = Some(error),
                }
            }
        }
    });
}

fn eligible(node: &RemoteNode) -> bool {
    let name = node.name.trim().to_ascii_lowercase();
    !name.is_empty()
        && node.name.trim() == node.name
        && !name.chars().any(char::is_control)
        && !name.contains('/')
        && name != "thisbe"
        && !name.ends_with("-cli")
        && !name.ends_with("-acp")
        && node.api_key_env.as_deref().map(str::trim).is_some_and(|key| {
            !key.is_empty() && !key.eq_ignore_ascii_case(murmur_core::GCLOUD_ADC_ENV_MARKER)
        })
}

fn field(ui: &mut Ui, label: &str, draw: impl FnOnce(&mut Ui)) {
    let width = ui.available_width();
    ui.horizontal(|ui| {
        ui.spacing = 8.0;
        ui.vertical(148.0, |ui| {
            ui.styled_text(
                label,
                TextStyle::new(11.0).weight(Weight::Medium).wrap(144.0),
                TEXT_SECONDARY,
            );
        });
        ui.vertical((width - 156.0).max(80.0), draw);
    });
}

fn input(ui: &mut Ui, label: &str, hint: &str, value: &mut String) {
    field(ui, label, |ui| {
        ui.add(TextEdit::new(value).hint(hint).width(ui.available_width()));
    });
}

fn draw_form(
    ui: &mut Ui,
    state: &mut AccountSettings,
    config: &AppConfig,
    snapshot: Option<&DashboardSnapshot>,
) {
    let old_mode = state.mode;
    ui.add(Segmented::new(&mut state.mode, &["Agent login", "API connection"]).fit().scale(0.9));
    if old_mode != state.mode {
        state.clear_identity();
    }
    let mut ready = false;
    if state.mode == 0 {
        let labels: Vec<_> = VENDORS.iter().map(|v| v.1).collect();
        field(ui, "Vendor", |ui| {
            if let Some(index) = pick_account_option(ui, "account_vendors", labels[state.vendor], &labels)
                && index != state.vendor
            {
                state.vendor = index;
                state.clear_identity();
            }
        });
        let (_, vendor, variable) = VENDORS[state.vendor];
        let help = if variable == "HOME" {
            format!(
                "Start {vendor} with a dedicated HOME and sign in there. Check the active account \
                 in the client. Some vendors share OS keyring logins."
            )
        } else {
            format!(
                "Sign in through {vendor} first. Use a separate {variable} folder per login \
                 and check the active account in the client."
            )
        };
        ui.styled_text(&help, TextStyle::new(11.5).wrap(ui.available_width()), TEXT_SECONDARY);
        input(ui, variable, "Full path of the vendor profile folder", &mut state.home);
        ready = !state.home.trim().is_empty();
    } else {
        ui.styled_text(
            "Add a connection below under Connected Providers with its own key name. \
             Select it here to enable a model for this project.",
            TextStyle::new(11.5).wrap(ui.available_width()), TEXT_SECONDARY,
        );
        let nodes = &config.remote_nodes;
        let mut names: Vec<_> = nodes.iter()
            .filter(|n| eligible(n))
            .map(|n| n.name.as_str())
            .collect();
        names.sort_unstable();
        if names.is_empty() {
            ui.styled_text("No keyed API connections yet.", TextStyle::new(11.0), DOT_WARN);
        } else {
            field(ui, "Connection", |ui| {
                let selected = if state.connection.is_empty() {
                    "Choose a connection"
                } else {
                    &state.connection
                };
                if let Some(index) = pick_account_option(ui, "account_connections", selected, &names)
                    && state.connection != names[index]
                {
                    if state.name.is_empty() || state.name == state.connection {
                        state.name = names[index].to_string();
                    }
                    state.connection = names[index].to_string();
                    state.model.clear();
                    state.error = None;
                }
            });
            if let Some(remote) = snapshot.and_then(|s| s.remote_nodes.iter()
                .find(|n| n.name.eq_ignore_ascii_case(&state.connection)))
                && remote.online && !remote.models.is_empty()
            {
                let ids: Vec<_> = remote.models.iter().map(String::as_str).collect();
                field(ui, "Available models", |ui| {
                    if let Some(i) = pick_account_option(ui, "account_models", "Choose a model", &ids) {
                        state.model = ids[i].to_owned();
                    }
                });
            }
            input(ui, "Model ID", "Upstream model ID, e.g. deepseek-chat", &mut state.model);
            ready = names.contains(&state.connection.as_str()) && !state.model.trim().is_empty();
        }
    }
    input(ui, "Account name", "Unique in this project, e.g. work-2", &mut state.name);
    input(ui, "Project folder", "Full path of the exact project to enable", &mut state.project);
    ready &= !state.name.trim().is_empty() && !state.project.trim().is_empty();
    ui.horizontal(|ui| {
        if rfc_action_button(ui, "Enable for project", Some(SEMANTIC_TEAL), 145.0, ready, true) {
            let result = if state.mode == 0 {
                state.draft().save()
            } else {
                state.api_draft().save()
            };
            match result {
                Ok(()) => {
                    state.finish_add();
                    state.reload();
                    ui.ctx.toast(Some(Icon::Check), "Account enabled for this project");
                }
                Err(error) => state.error = Some(error),
            }
        }
        if rfc_action_button(ui, "Cancel", None, 72.0, true, false) {
            state.adding = false;
            state.clear_identity();
            state.project.clear();
        }
    });
}

fn draw_account(
    ui: &mut Ui,
    brands: &BrandTextureAtlas,
    vendor: &str,
    title: &str,
    folder: &str,
    detail: &str,
) -> bool {
    draw_rfc_divider(ui);
    let width = ui.available_width();
    ui.horizontal(|ui| {
        ui.spacing = 10.0;
        let badge = ui.allocate(vec2(28.0, 28.0));
        let brand = BrandTextureAtlas::infer_provider_only(vendor, None, None);
        if let Some(key) = brand && let Some(img) = brands.get(key) {
            draw_brand_texture_medallion(
                &mut ui.painter(),
                badge.center(),
                13.0,
                img,
                key.signature_color().unwrap_or(BORDER_STRONG),
            );
        } else {
            ui.painter().icon(badge.center(), 16.0, Icon::User, TEXT_SECONDARY);
        }
        ui.vertical((width - 124.0).max(60.0), |ui| {
            ui.spacing = 2.0;
            ui.styled_text(
                title,
                TextStyle::new(12.5).weight(Weight::Semibold).wrap(ui.available_width()),
                TEXT_PRIMARY,
            );
            ui.styled_text(
                &format!("Project   {folder}"),
                TextStyle::new(11.0).mono().wrap(ui.available_width()),
                TEXT_SECONDARY,
            );
            ui.styled_text(
                detail,
                TextStyle::new(11.0).mono().wrap(ui.available_width()),
                TEXT_MUTED,
            );
        });
        rfc_action_button(ui, "Remove", None, 76.0, true, false)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn repeat_add_keeps_project_and_vendor_but_clears_the_previous_identity() {
        for (index, (vendor, _, _)) in VENDORS.iter().enumerate() {
            let mut state = AccountSettings {
                adding: true,
                vendor: index,
                name: " work-1 ".into(),
                home: " /profiles/one ".into(),
                project: " /code/Project A ".into(),
                ..Default::default()
            };
            let account = state.draft();
            assert_eq!(account.name, "work-1");
            assert_eq!(account.home, std::path::Path::new("/profiles/one"));
            assert_eq!(account.project, std::path::Path::new("/code/Project A"));

            state.finish_add();
            let next = state.draft();
            assert_eq!(next.vendor, *vendor);
            assert_eq!(next.project, account.project);
            assert!(next.name.is_empty() && next.home.as_os_str().is_empty());
            assert!(state.expanded && !state.adding);
        }
    }

    #[test]
    fn redraw_preserves_cached_accounts_and_unsaved_fields() {
        let mut state = AccountSettings {
            adding: true,
            expanded: true,
            name: "work-1".into(),
            home: "/profiles/one".into(),
            project: "/code/Project A".into(),
            ..Default::default()
        };
        let saved = state.draft();
        state.loaded = Some(Ok((vec![saved.clone()], vec![])));
        state.name = "work-2".into();
        state.home = "/profiles/two".into();
        let mut ctx = Context::new();
        let brands = BrandTextureAtlas::default();
        for (i, width) in [640.0, 640.0, 1280.0].into_iter().enumerate() {
            ctx.begin_frame(vec2(width, 720.0), 1.0, 0.05 * i as f64, &[]);
            region(&mut ctx, "providers", rect(0.0, 0.0, width, 720.0), |ui| {
                show(ui, &brands, &mut state, &AppConfig::default(), None);
            });
            ctx.end_frame();
        }
        assert_eq!(state.loaded, Some(Ok((vec![saved], vec![]))));
        assert_eq!(state.name, "work-2");
        assert_eq!(state.home, "/profiles/two");
    }

    fn fixture_config() -> AppConfig {
        let mut config = AppConfig::default();
        config.remote_nodes.clear();
        config.secrets_env_path.clear();
        config.extra_env_paths.clear();
        config.storage.dynamic_nodes_path.clear();
        config
    }

    fn preset(id: &str) -> ProviderStatusEntry {
        ProviderStatusEntry {
            preset: murmur_core::default_provider_presets().into_iter().find(|p| p.id == id).unwrap(),
            detected_env_key: Some(format!("MURMUR_TEST_{}_KEY", id.to_ascii_uppercase())),
            key_detected: true,
            key_source: None,
            configured: false,
        }
    }

    fn node(name: &str, key: Option<&str>) -> RemoteNode {
        RemoteNode {
            name: name.into(),
            url: "https://example.invalid/v1".into(),
            api_key_env: key.map(str::to_owned),
            protocol: RemoteProtocol::OpenAi,
            ephemeral: true,
        }
    }

    #[test]
    fn only_named_keyed_connections_can_be_selected_even_without_local_env_values() {
        let key = Some("MURMUR_TEST_KEY_ON_DAEMON_ONLY");
        assert!(eligible(&node("kimi-2", key)));
        for name in ["", "THISBE", "example-cli", "test-ACP", "a/b", "a\nb", " padded"] {
            assert!(!eligible(&node(name, key)));
        }
        for key in [None, Some("  "), Some(murmur_core::GCLOUD_ADC_ENV_MARKER)] {
            assert!(!eligible(&node("invalid", key)));
        }
    }

    #[test]
    fn poe_and_anthropic_use_separate_slots_for_each_account() {
        for id in ["poe", "anthropic"] {
            let mut entry = preset(id);
            entry.detected_env_key = None;
            let key = &entry.preset.env_keys[0];
            let cfg = fixture_config();
            assert_eq!(provider_slot(&entry, &cfg, &[]), (id.into(), key.clone()));
            entry.configured = true;
            let nodes = vec![(node(id, Some(key)), false)];
            assert_eq!(provider_slot(&entry, &cfg, &nodes), (format!("{id}-2"), format!("{key}_2")));
        }
    }

    #[test]
    fn next_preset_skips_both_names_and_bound_keys() {
        let mut entry = preset("kimi");
        entry.configured = true;
        let nodes = vec![
            (node("KIMI-2", None), true),
            (node("other", Some("murmur_test_kimi_key_3")), false),
        ];
        let mut state = ModelsSettingsState::default();
        select_provider_preset(&mut state, &entry, &fixture_config(), &nodes);
        assert_eq!(state.new_node_name, "kimi-4");
        assert_eq!(state.new_node_api_key_env, "MURMUR_TEST_KIMI_KEY_4");
    }

    #[test]
    fn ten_kimi_and_ten_deepseek_connections_keep_separate_keys_and_project_registrations() {
        let mut config = fixture_config();
        let mut providers = ModelsSettingsState::default();
        let mut accounts = Vec::new();
        for vendor in ["kimi", "deepseek"] {
            let mut entry = preset(vendor);
            for i in 1..=10 {
                providers.new_node_secret_value = "discarded fixture".into();
                providers.show_secret = true;
                let nodes = config.effective_remote_nodes_with_source();
                select_provider_preset(&mut providers, &entry, &config, &nodes);
                let name = if i == 1 { vendor.into() } else { format!("{vendor}-{i}") };
                let key = entry.detected_env_key.as_deref().unwrap();
                let key = if i == 1 { key.into() } else { format!("{key}_{i}") };
                assert_eq!(providers.new_node_name, name);
                assert_eq!(providers.new_node_api_key_env, key);
                assert!(providers.new_node_secret_value.is_empty() && !providers.show_secret);
                config.remote_nodes.push(node(&name, Some(&key)));
                accounts.push(ApiAccount {
                    name: name.clone(),
                    connection: name,
                    model: format!("{vendor}-model"),
                    project: "/code/Project".into(),
                });
                entry.configured = true;
            }
        }
        let mut state = AccountSettings {
            mode: 1,
            adding: true,
            expanded: true,
            name: "work".into(),
            connection: "deepseek-10".into(),
            model: "  another-model  ".into(),
            project: "/code/Project".into(),
            loaded: Some(Ok((vec![], accounts))),
            ..Default::default()
        };
        let mut ctx = Context::new();
        let brands = BrandTextureAtlas::default();
        for (i, width) in [640.0, 1280.0].into_iter().enumerate() {
            ctx.begin_frame(vec2(width, 720.0), 1.0, 0.05 * i as f64, &[]);
            region(&mut ctx, "providers", rect(0.0, 0.0, width, 720.0), |ui| {
                show(ui, &brands, &mut state, &config, None);
            });
            ctx.end_frame();
        }
        assert_eq!(state.api_draft().target(), "deepseek-10/another-model");
        assert_eq!(state.loaded.as_ref().unwrap().as_ref().unwrap().1.len(), 20);
        state.finish_add();
        assert_eq!(state.mode, 1);
        assert_eq!(state.project, "/code/Project");
        assert!(state.name.is_empty() && state.connection.is_empty() && state.model.is_empty());
    }
}
