//! Native, local account registrations. Only vendor clients handle sign-in.
use super::*;
use murmur_core::AgentAccount;

const VENDORS: [(&str, &str, &str); 4] = [
    ("codex", "Codex", "CODEX_HOME"),
    ("claude", "Claude", "CLAUDE_CONFIG_DIR"),
    ("hermes", "Hermes", "HERMES_HOME"),
    ("opencode", "OpenCode", "XDG_DATA_HOME"),
];

#[derive(Clone, Debug, Default)]
pub(super) struct AccountSettings {
    loaded: Option<Result<Vec<AgentAccount>, String>>,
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
        self.loaded = Some(AgentAccount::load());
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

    fn finish_add(&mut self) {
        self.adding = false;
        self.name.clear();
        self.home.clear();
        // Keep vendor and project selected for the next account.
        self.expanded = true;
    }
}

pub(super) fn show(ui: &mut Ui, brands: &BrandTextureAtlas, state: &mut AccountSettings) {
    if state.loaded.is_none() {
        state.reload();
    }
    rfc_card(ui, |ui| {
        let count = match &state.loaded {
            Some(Ok(accounts)) => accounts.len(),
            _ => 0,
        };
        ui.horizontal(|ui| {
            ui.spacing = 6.0;
            ui.styled_text("Agent accounts", TextStyle::new(13.5).weight(Weight::Semibold), TEXT_PRIMARY);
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
            "The chat you open leads the work. Enable other accounts for each project on this machine.",
            TextStyle::new(11.5),
            TEXT_SECONDARY,
        );
        if let Some(Err(error)) = &state.loaded {
            ui.styled_text(error, TextStyle::new(11.5), DOT_BAD);
            return;
        }
        if state.adding {
            draw_rfc_divider(ui);
            draw_form(ui, state);
        }
        if let Some(error) = &state.error {
            ui.styled_text(error, TextStyle::new(11.5), DOT_BAD);
        }
        if state.expanded && let Some(Ok(accounts)) = &state.loaded {
            let mut remove = None;
            for account in accounts {
                draw_rfc_divider(ui);
                if draw_account(ui, brands, account) {
                    remove = Some(account);
                }
            }
            if !accounts.is_empty() {
                ui.styled_text(
                    "Removing an account here only disables it for the listed project. Your vendor login stays intact.",
                    TextStyle::new(11.0),
                    TEXT_MUTED,
                );
            }
            if let Some(account) = remove {
                match account.remove() {
                    Ok(()) => state.reload(),
                    Err(error) => state.error = Some(error),
                }
            }
        }
    });
}

fn draw_form(ui: &mut Ui, state: &mut AccountSettings) {
    let labels = VENDORS.map(|(_, label, _)| label);
    let previous = state.vendor;
    ui.add(Segmented::new(&mut state.vendor, &labels).fit().scale(0.9));
    if previous != state.vendor {
        state.home.clear();
        state.error = None;
    }
    let (_, vendor, variable) = VENDORS[state.vendor];
    ui.styled_text(
        &format!("Sign in through {vendor} first. Use a separate {variable} folder for each login."),
        TextStyle::new(11.5),
        TEXT_SECONDARY,
    );
    let width = ui.available_width();
    for (label, hint, value) in [
        ("Account name", "Unique in this project, e.g. work-2", &mut state.name),
        (variable, "Full path of the vendor profile folder", &mut state.home),
        ("Project folder", "Full path of the exact project to enable", &mut state.project),
    ] {
        ui.horizontal(|ui| {
            ui.spacing = 8.0;
            ui.vertical(140.0, |ui| {
                ui.styled_text(label, TextStyle::new(11.0).weight(Weight::Medium), TEXT_SECONDARY);
            });
            ui.add(TextEdit::new(value).hint(hint).width((width - 148.0).max(80.0)));
        });
    }
    let ready = [&state.name, &state.home, &state.project].iter().all(|v| !v.trim().is_empty());
    ui.horizontal(|ui| {
        if rfc_action_button(ui, "Enable for project", Some(SEMANTIC_TEAL), 145.0, ready, true) {
            match state.draft().save() {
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
            state.home.clear();
            state.name.clear();
            state.project.clear();
            state.error = None;
        }
    });
}

fn draw_account(ui: &mut Ui, brands: &BrandTextureAtlas, account: &AgentAccount) -> bool {
    let title = VENDORS.iter().find(|v| v.0 == account.vendor)
        .map(|v| v.1).unwrap_or(&account.vendor);
    let width = ui.available_width();
    ui.horizontal(|ui| {
        ui.spacing = 10.0;
        let badge = ui.allocate(vec2(28.0, 28.0));
        let brand = BrandTextureAtlas::infer_provider_only(&account.vendor, None, None);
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
                &format!("{title} · {}", account.name),
                TextStyle::new(12.5).weight(Weight::Semibold),
                TEXT_PRIMARY,
            );
            ui.styled_text(
                &format!("Project   {}", account.project.display()),
                TextStyle::new(11.0).mono(),
                TEXT_SECONDARY,
            );
            ui.styled_text(
                &format!("Profile   {}", account.home.display()),
                TextStyle::new(11.0).mono(),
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
        state.loaded = Some(Ok(vec![saved.clone()]));
        state.name = "work-2".into();
        state.home = "/profiles/two".into();
        let mut ctx = Context::new();
        let brands = BrandTextureAtlas::default();
        for (i, width) in [640.0, 640.0, 1280.0].into_iter().enumerate() {
            ctx.begin_frame(vec2(width, 720.0), 1.0, 0.05 * i as f64, &[]);
            region(&mut ctx, "providers", rect(0.0, 0.0, width, 720.0), |ui| {
                show(ui, &brands, &mut state);
            });
            ctx.end_frame();
        }
        assert_eq!(state.loaded, Some(Ok(vec![saved])));
        assert_eq!(state.name, "work-2");
        assert_eq!(state.home, "/profiles/two");
    }
}
