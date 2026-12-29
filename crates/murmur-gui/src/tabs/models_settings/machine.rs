//! A short form for a computer on the user's own network that runs a model server.
use std::net::Ipv6Addr;

use super::*;

const OLLAMA_PORT: u16 = 11434;

#[derive(Clone, Debug, Default)]
pub(super) struct MachineForm {
    name: String,
    address: String,
    often_off: bool,
}

/// Accepts what people know about their machine: `192.168.1.20`, `laptop.local:1234` or a full URL.
fn machine_url(address: &str) -> Option<String> {
    let typed = address.trim();
    let address = typed.trim_end_matches('/');
    let full = if typed.contains("://") {
        address.to_owned()
    } else if address.parse::<Ipv6Addr>().is_ok() {
        format!("http://[{address}]:{OLLAMA_PORT}")
    } else {
        let (host, path) = address.split_once('/').map_or((address, ""), |(host, path)| (host, path));
        let has_port = host.rsplit(']').next().is_some_and(|rest| rest.contains(':'));
        let port = if has_port { String::new() } else { format!(":{OLLAMA_PORT}") };
        let path = if path.is_empty() { String::new() } else { format!("/{path}") };
        format!("http://{host}{port}{path}")
    };
    if full.ends_with(':') || full.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return None;
    }
    let url = reqwest::Url::parse(&full).ok()?;
    let plain = url.username().is_empty() && url.password().is_none()
        && url.query().is_none() && url.fragment().is_none();
    (matches!(url.scheme(), "http" | "https") && url.has_host() && plain).then_some(full)
}

fn add(form: &MachineForm, config: &AppConfig) -> Result<NodeEditAction, &'static str> {
    let name = form.name.trim();
    if name.is_empty() || name.len() > 64 || name.contains('/') {
        return Err("Give the machine a short name without a slash.");
    }
    if config.effective_remote_nodes().iter().any(|node| node.name.eq_ignore_ascii_case(name)) {
        return Err("This name is already in the list. Choose another one.");
    }
    let url = machine_url(&form.address)
        .ok_or("Enter an address such as 192.168.1.20 or http://192.168.1.20:11434.")?;
    Ok(NodeEditAction::Add {
        name: name.to_owned(),
        url,
        ephemeral: form.often_off,
        api_key_env: None,
        secret: None,
        protocol: RemoteProtocol::OpenAi,
    })
}

pub(super) fn show(
    ui: &mut Ui,
    state: &mut ModelsSettingsState,
    config: &AppConfig,
    live: &LiveDataState,
    pending_cmds: &mut Vec<ClientCommand>,
) {
    let width = ui.available_width();
    ui.space(6.0);
    draw_rfc_divider(ui);
    ui.space(4.0);
    ui.styled_text("Add a machine", TextStyle::new(11.5).weight(Weight::Semibold), TEXT_MUTED);
    ui.styled_text(
        "For a computer on your own network that runs Ollama or another model server. \
         Without a port, Ollama's is used.",
        TextStyle::new(10.5).wrap(width),
        TEXT_MUTED,
    );
    let old_spacing = ui.spacing;
    ui.spacing = 6.0;
    let gap = 6.0;
    ui.horizontal(|ui| {
        ui.spacing = gap;
        let name = ((width - gap) * 0.36).clamp(88.0, 200.0);
        ui.add(TextEdit::new(&mut state.machine.name).hint("Name, e.g. laptop").width(name));
        ui.add(
            TextEdit::new(&mut state.machine.address)
                .hint("Address, e.g. 192.168.1.20")
                .width((width - name - gap).max(120.0)),
        );
    });
    let url = machine_url(&state.machine.address);
    let ready = url.is_some() && !state.machine.name.trim().is_empty();
    ui.horizontal(|ui| {
        ui.spacing = gap;
        let often_off = state.machine.often_off;
        let dot = if often_off { SEMANTIC_TEAL } else { DOT_IDLE };
        if rfc_action_button(ui, "Often switched off", Some(dot), 134.0, true, often_off) {
            state.machine.often_off = !often_off;
        }
        let test = if live.provider_testing { "…" } else { "Test" };
        let can_test = ready && !live.provider_testing;
        if rfc_action_button(ui, test, Some(SEMANTIC_TEAL), 54.0, can_test, false)
            && let Some(url) = url.clone()
        {
            pending_cmds.push(ClientCommand::TestProvider {
                label: state.machine.name.trim().to_owned(),
                req: ProviderTestRequest {
                    url,
                    protocol: RemoteProtocol::OpenAi,
                    api_key_env: None,
                    api_key_override: None,
                },
            });
        }
        if rfc_action_button(ui, "Add machine", Some(DOT_OK), 104.0, ready, ready) {
            match add(&state.machine, config) {
                Ok(action) => {
                    state.node_action = Some(action);
                    state.machine = MachineForm::default();
                }
                Err(why) => ui.ctx.toast(Some(Icon::Warning), why),
            }
        }
    });
    draw_test_result(ui, live, state.machine.name.trim());
    ui.styled_text(
        "The model server must accept connections from your network. \
         Use Thisbe for machines elsewhere or other people's.",
        TextStyle::new(10.5).wrap(width),
        TEXT_MUTED,
    );
    ui.spacing = old_spacing;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_plain_address_becomes_an_ollama_url() {
        for (typed, url) in [
            ("192.168.1.20", "http://192.168.1.20:11434"),
            (" laptop.local/ ", "http://laptop.local:11434"),
            ("laptop:1234", "http://laptop:1234"),
            ("laptop/v1", "http://laptop:11434/v1"),
            ("laptop:8000/v1/", "http://laptop:8000/v1"),
            ("fd00::20", "http://[fd00::20]:11434"),
            ("[fd00::20]", "http://[fd00::20]:11434"),
            ("[fd00::20]:8000", "http://[fd00::20]:8000"),
            // A full URL is kept as it is, also without a port.
            ("https://models.example", "https://models.example"),
            ("http://192.168.1.20:11434", "http://192.168.1.20:11434"),
        ] {
            assert_eq!(machine_url(typed).as_deref(), Some(url), "{typed}");
        }
        for typed in ["", "  ", "/", "my laptop", "ftp://laptop", "http://", "user:pw@laptop", "laptop:port", "laptop:", "https:///", "laptop?x=1"] {
            assert_eq!(machine_url(typed), None, "{typed}");
        }
    }

    #[test]
    fn a_machine_needs_a_free_name_and_no_key() {
        let mut config = AppConfig::default();
        let mut form = MachineForm { name: " laptop ".into(), address: "192.168.1.20".into(), often_off: true };
        let Ok(NodeEditAction::Add { name, url, ephemeral, api_key_env, secret, .. }) = add(&form, &config) else {
            panic!("a valid machine is added");
        };
        assert_eq!((name.as_str(), url.as_str(), ephemeral), ("laptop", "http://192.168.1.20:11434", true));
        assert!(api_key_env.is_none() && secret.is_none());
        config.remote_nodes.push(RemoteNode {
            name: "Laptop".into(),
            url,
            ephemeral: false,
            api_key_env: None,
            protocol: RemoteProtocol::OpenAi,
        });
        assert!(add(&form, &config).is_err());
        for name in ["", "a/b"] {
            form.name = name.into();
            assert!(add(&form, &config).is_err());
        }
    }
}
