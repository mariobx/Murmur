#![forbid(unsafe_code)]

use std::path::{Path, PathBuf};

use murmur_core::list_secret_env_keys;
use serde::Serialize;
use serde_json::json;

use crate::cli_bridge::find_in_path;

use super::Launch;

#[derive(Debug, Clone, Serialize)]
pub struct HarnessInfo {
    pub id: &'static str,
    pub name: &'static str,
    pub vendor: &'static str,
    pub installed: bool,
    pub install_hint: &'static str,
}

pub struct HarnessSpec {
    pub id: &'static str,
    pub name: &'static str,
    pub vendor: &'static str,
    pub adapter_bins: &'static [&'static str],
    pub args: &'static [&'static str],
    pub install_hint: &'static str,
}

pub const BUILTIN_HARNESSES: &[HarnessSpec] = &[
    HarnessSpec {
        id: "codex",
        name: "Codex CLI",
        vendor: "OpenAI",
        adapter_bins: &["codex-acp"],
        args: &[],
        install_hint: "npm install -g @agentclientprotocol/codex-acp",
    },
    HarnessSpec {
        id: "gemini-cli",
        name: "Gemini CLI",
        vendor: "Google",
        adapter_bins: &["gemini"],
        args: &["--acp"],
        install_hint: "npm install -g @google/gemini-cli",
    },
    HarnessSpec {
        id: "antigravity",
        name: "Antigravity",
        vendor: "Google",
        // The desktop editor can also install a command named antigravity.
        adapter_bins: &["agy"],
        args: &["acp"],
        install_hint: "Install Google Antigravity CLI",
    },
    HarnessSpec {
        id: "cursor",
        name: "Cursor Agent",
        vendor: "Cursor",
        adapter_bins: &["cursor-agent"],
        args: &["acp"],
        install_hint: "Install Cursor CLI",
    },
    HarnessSpec {
        id: "kimi",
        name: "Kimi Code",
        vendor: "Moonshot",
        adapter_bins: &["kimi"],
        args: &["acp"],
        install_hint: "npm install -g @moonshot-ai/kimi-code",
    },
    HarnessSpec {
        id: "deepseek",
        name: "DeepSeek CLI",
        vendor: "DeepSeek",
        adapter_bins: &["deepseek-acp"],
        args: &[],
        install_hint: "npm install -g deepseek-acp",
    },
    HarnessSpec {
        id: "minimax",
        name: "MiniMax CLI",
        vendor: "MiniMax",
        adapter_bins: &["mcode"],
        args: &["acp"],
        install_hint: "npm install -g @minimax-ai/code",
    },
    HarnessSpec {
        id: "qwen-code",
        name: "Qwen Code",
        vendor: "Alibaba",
        adapter_bins: &["qwen"],
        args: &["--acp"],
        install_hint: "npm install -g @qwen-code/qwen-code",
    },
    HarnessSpec {
        id: "glm",
        name: "GLM / Z.ai",
        vendor: "Zhipu",
        adapter_bins: &["glm-acp-agent"],
        args: &[],
        install_hint: "npm install -g glm-acp-agent",
    },
    HarnessSpec {
        id: "grok",
        name: "Grok CLI",
        vendor: "xAI",
        adapter_bins: &["grok"],
        args: &["agent", "stdio"],
        install_hint: "npm install -g @xai-official/grok",
    },
    HarnessSpec {
        id: "mistral",
        name: "Mistral Vibe",
        vendor: "Mistral",
        adapter_bins: &["vibe-acp"],
        args: &[],
        install_hint: "Install Mistral Vibe CLI",
    },
    HarnessSpec {
        id: "opencode",
        name: "OpenCode",
        vendor: "OpenCode",
        adapter_bins: &["opencode"],
        args: &["acp"],
        install_hint: "npm install -g opencode-ai",
    },
    // Poe has no ACP agent of its own. OpenCode can sign in to Poe and use its models.
    // It comes after OpenCode, so having OpenCode does not make Poe the default.
    HarnessSpec {
        id: "poe",
        name: "Poe",
        vendor: "Poe",
        adapter_bins: &["opencode"],
        args: &["acp"],
        install_hint: "npm install -g opencode-ai, then use /connect in OpenCode and select Poe",
    },
    HarnessSpec {
        id: "hermes",
        name: "Hermes Agent",
        vendor: "Nous",
        adapter_bins: &["hermes"],
        args: &["acp"],
        install_hint: "Install Hermes Agent",
    },
    HarnessSpec {
        id: "goose",
        name: "Goose",
        vendor: "Block",
        adapter_bins: &["goose"],
        args: &["acp"],
        install_hint: "Install Goose CLI",
    },
    HarnessSpec {
        id: "aider",
        name: "Aider",
        vendor: "Aider",
        adapter_bins: &["aider-acp"],
        args: &[],
        install_hint: "Use Custom ACP for a local Aider bridge, or provide an aider-acp executable.",
    },
    HarnessSpec {
        id: "cline",
        name: "Cline",
        vendor: "Cline",
        adapter_bins: &["cline"],
        args: &["--acp"],
        install_hint: "npm install -g cline",
    },
    HarnessSpec {
        id: "roo",
        name: "Roo Code",
        vendor: "Roo",
        adapter_bins: &["roo-acp"],
        args: &[],
        install_hint: "Legacy entry. No maintained Roo ACP adapter verified.",
    },
    HarnessSpec {
        id: "amp",
        name: "Amp",
        vendor: "Sourcegraph",
        adapter_bins: &["amp-acp"],
        args: &[],
        install_hint: "Install Amp and the community amp-acp binary from github.com/tao12345666333/amp-acp",
    },
    HarnessSpec {
        id: "droid",
        name: "Droid",
        vendor: "Factory",
        adapter_bins: &["droid"],
        args: &["exec", "--output-format", "acp-daemon"],
        install_hint: "npm install -g droid",
    },
    HarnessSpec {
        id: "auggie",
        name: "Auggie",
        vendor: "Augment",
        adapter_bins: &["auggie"],
        args: &["--acp"],
        install_hint: "Install Augment Auggie CLI",
    },
    HarnessSpec {
        id: "kiro",
        name: "Kiro CLI",
        vendor: "AWS",
        adapter_bins: &["kiro-cli"],
        args: &["acp"],
        install_hint: "Install AWS Kiro CLI",
    },
    HarnessSpec {
        id: "claude-code",
        name: "Claude Code",
        vendor: "Anthropic",
        adapter_bins: &["claude-agent-acp"],
        args: &[],
        install_hint: "npm install -g @agentclientprotocol/claude-agent-acp",
    },
];

/// Settings for OpenCode, which runs commands without asking unless it is told to ask.
///
/// They win over the user's and the project's settings. An agent's own rules win over the general
/// ones, so the built-in agents get them too. Versions 1 and 2 of OpenCode both read this form.
fn opencode_config(only_poe: bool) -> String {
    let ask = json!({
        "*": "ask",
        "read": { "*": "allow", "*.env": "ask", "*.env.*": "ask" },
        "glob": "allow",
        "grep": "allow",
        "list": "allow",
        "todowrite": "allow",
        "question": "allow",
    });
    let mut config = json!({
        "permission": ask,
        "agent": { "build": { "permission": ask }, "plan": { "permission": ask } },
    });
    if only_poe {
        config["enabled_providers"] = json!(["poe"]);
    }
    config.to_string()
}

/// Match a profile only to its explicit adapter. A custom adapter comes
/// exclusively from the host's configuration and must be installed.
pub(super) fn account_harnesses(custom_cmd: Option<&str>) -> impl Iterator<Item = (&'static str, &'static str)> {
    account_harnesses_with(custom_cmd, find_in_path)
}

fn account_harnesses_with(
    custom_cmd: Option<&str>, find: fn(&str) -> Option<PathBuf>,
) -> impl Iterator<Item = (&'static str, &'static str)> {
    let custom = custom_cmd.and_then(|cmd| cmd.split_whitespace().next()).and_then(find);
    BUILTIN_HARNESSES.iter().map(|spec| spec.id)
        .chain(custom.map(|_| "custom"))
        .filter_map(|id| {
            let vendor = if id == "claude-code" { "claude" } else { id };
            murmur_core::ACCOUNT_VENDORS.iter().any(|row| row.0 == vendor).then_some((vendor, id))
        })
}

pub(super) fn account_installed(vendor: &str, custom_cmd: Option<&str>) -> bool {
    account_harnesses(custom_cmd).any(|(name, id)| {
        name == vendor && (id == "custom" || BUILTIN_HARNESSES.iter()
            .any(|spec| spec.id == id && available(spec, find_in_path)))
    })
}

fn available(spec: &HarnessSpec, find: fn(&str) -> Option<PathBuf>) -> bool {
    spec.adapter_bins.iter().any(|bin| find(bin).is_some())
        && (spec.id != "claude-code" || find("claude").is_some())
}

pub fn list_harnesses(custom_cmd: Option<&str>) -> Vec<HarnessInfo> {
    list_harnesses_with(custom_cmd, find_in_path)
}

fn list_harnesses_with(
    custom_cmd: Option<&str>,
    find: fn(&str) -> Option<PathBuf>,
) -> Vec<HarnessInfo> {
    let mut out: Vec<HarnessInfo> = BUILTIN_HARNESSES
        .iter()
        .map(|spec| {
            let installed = available(spec, find);
            HarnessInfo {
                id: spec.id,
                name: spec.name,
                vendor: spec.vendor,
                installed,
                install_hint: spec.install_hint,
            }
        })
        .collect();

    if let Some(cmd) = custom_cmd
        && !cmd.trim().is_empty()
    {
        out.push(HarnessInfo {
            id: "custom",
            name: "Custom ACP",
            vendor: "Custom",
            installed: cmd.split_whitespace().next().and_then(find).is_some(),
            install_hint: "Check the executable in custom_acp_command in config.toml",
        });
    }

    out
}

pub fn build_launch(
    harness_id: Option<&str>,
    custom_cmd: Option<&str>,
    secrets_env: &Path,
) -> Result<Launch, String> {
    build_launch_with(harness_id, custom_cmd, secrets_env, find_in_path)
}

fn build_launch_with(
    harness_id: Option<&str>,
    custom_cmd: Option<&str>,
    secrets_env: &Path,
    find: fn(&str) -> Option<PathBuf>,
) -> Result<Launch, String> {
    match harness_id {
        Some("custom") => {
            let cmd = custom_cmd
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| {
                    "custom harness selected but custom_acp_command is not configured".to_string()
                })?;

            let mut parts = cmd.split_whitespace();
            let prog = parts
                .next()
                .ok_or_else(|| "custom_acp_command is empty".to_string())?;
            let args: Vec<String> = parts.map(str::to_string).collect();
            let program = find(prog).ok_or_else(|| {
                "Custom ACP executable not found. Check custom_acp_command in config.toml.".to_string()
            })?;
            let env_remove = list_secret_env_keys(secrets_env);

            Ok(Launch {
                name: "Custom ACP",
                program,
                account: None,
                worker: false,
                args,
                env: Vec::new(),
                env_remove,
                session_meta: Default::default(),
                ask_mode: None,
                approve_all: false,
            })
        }
        Some("claude-code") => {
            let adapter = find("claude-agent-acp").ok_or_else(|| {
                "claude-agent-acp not found in PATH. Install with: npm install -g @agentclientprotocol/claude-agent-acp".to_string()
            })?;
            let claude = find("claude")
                .ok_or_else(|| "Claude Code is not installed".to_string())?;
            Ok(Launch::claude_code(adapter, &claude, secrets_env))
        }
        Some(id) => {
            let spec = BUILTIN_HARNESSES
                .iter()
                .find(|s| s.id == id)
                .ok_or_else(|| format!("unknown harness id: {id}"))?;

            let program = spec
                .adapter_bins
                .iter()
                .find_map(|bin| find(bin))
                .ok_or_else(|| {
                    format!(
                        "harness '{}' is not installed. {}",
                        spec.name, spec.install_hint
                    )
                })?;

            let args = spec.args.iter().map(|s| (*s).to_string()).collect();
            let env = match spec.id {
                "opencode" | "poe" => {
                    vec![("OPENCODE_CONFIG_CONTENT".into(), opencode_config(spec.id == "poe"))]
                }
                _ => Vec::new(),
            };
            let env_remove = list_secret_env_keys(secrets_env);

            Ok(Launch {
                name: spec.name,
                program,
                account: None,
                worker: false,
                args,
                env,
                env_remove,
                session_meta: Default::default(),
                ask_mode: None,
                approve_all: false,
            })
        }
        None => {
            for spec in BUILTIN_HARNESSES {
                if available(spec, find) {
                    return build_launch_with(Some(spec.id), custom_cmd, secrets_env, find);
                }
            }

            if let Some(cmd) = custom_cmd
                && !cmd.trim().is_empty()
            {
                return build_launch_with(Some("custom"), custom_cmd, secrets_env, find);
            }

            let hints: Vec<String> = BUILTIN_HARNESSES
                .iter()
                .map(|s| format!("  - {}: {}", s.name, s.install_hint))
                .collect();
            Err(format!(
                "no ACP harness found in PATH. Install one of the following or set custom_acp_command in config.toml:\n{}",
                hints.join("\n")
            ))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Simulate PATH without changing process-wide state or picking up global installs.
    fn cli_only(bin: &str) -> Option<PathBuf> {
        (bin == "codex").then(|| Path::new("bin").join(bin))
    }

    fn adapter_only(bin: &str) -> Option<PathBuf> {
        (bin == "codex-acp").then(|| Path::new("bin").join(bin))
    }

    #[test]
    fn codex_cli_alone_is_not_an_acp_harness() {
        let hint = "npm install -g @agentclientprotocol/codex-acp";
        let harnesses = list_harnesses_with(None, cli_only);
        let codex = harnesses.iter().find(|h| h.id == "codex").unwrap();
        assert!(!codex.installed);
        assert_eq!(codex.install_hint, hint);
        let error = build_launch_with(Some("codex"), None, Path::new(""), cli_only).unwrap_err();
        assert!(error.contains(hint));
        assert!(build_launch_with(None, None, Path::new(""), cli_only).is_err());
    }

    #[test]
    fn codex_launches_the_adapter_without_a_subcommand() {
        let harnesses = list_harnesses_with(None, adapter_only);
        assert!(harnesses.iter().any(|h| h.id == "codex" && h.installed));
        for selection in [Some("codex"), None] {
            let launch = build_launch_with(selection, None, Path::new(""), adapter_only).unwrap();
            assert_eq!(launch.program, Path::new("bin").join("codex-acp"));
            assert!(launch.args.is_empty());
        }
    }

    fn any(bin: &str) -> Option<PathBuf> {
        Some(Path::new("bin").join(bin))
    }

    fn opencode_only(bin: &str) -> Option<PathBuf> {
        (bin == "opencode").then(|| Path::new("bin").join(bin))
    }

    /// Programs that share a vendor's name but do not speak ACP the way Murmur starts them.
    fn lookalikes_only(bin: &str) -> Option<PathBuf> {
        ["cursor", "vibe", "amp", "deepseek", "minimax", "glm", "aider", "roo", "codex", "poe", "antigravity"]
            .contains(&bin)
            .then(|| Path::new("bin").join(bin))
    }

    #[test]
    fn vendors_start_with_their_documented_command() {
        for (id, command) in [
            ("codex", "codex-acp"),
            ("gemini-cli", "gemini --acp"),
            ("antigravity", "agy acp"),
            ("cursor", "cursor-agent acp"),
            ("kimi", "kimi acp"),
            ("deepseek", "deepseek-acp"),
            ("minimax", "mcode acp"),
            ("qwen-code", "qwen --acp"),
            ("glm", "glm-acp-agent"),
            ("grok", "grok agent stdio"),
            ("mistral", "vibe-acp"),
            ("opencode", "opencode acp"),
            ("poe", "opencode acp"),
            ("hermes", "hermes acp"),
            ("goose", "goose acp"),
            ("cline", "cline --acp"),
            ("amp", "amp-acp"),
            ("aider", "aider-acp"),
            ("roo", "roo-acp"),
            ("claude-code", "claude-agent-acp"),
            ("droid", "droid exec --output-format acp-daemon"),
            ("auggie", "auggie --acp"),
            ("kiro", "kiro-cli acp"),
        ] {
            let launch = build_launch_with(Some(id), None, Path::new(""), any).unwrap();
            let mut words = command.split(' ');
            assert_eq!(launch.program, Path::new("bin").join(words.next().unwrap()), "{id}");
            assert_eq!(launch.args, words.collect::<Vec<_>>(), "{id}");
        }
    }

    #[test]
    fn named_accounts_select_only_the_requested_adapter() {
        let mut found = std::collections::HashSet::new();
        let custom = Some("opencode acp");
        for (vendor, id) in account_harnesses_with(custom, any) {
            assert!(found.insert(vendor), "duplicate profile vendor {vendor}");
            let account = murmur_core::AgentAccount {
                name: "second".into(), vendor: vendor.into(),
                home: PathBuf::from("home"), project: PathBuf::from("project"),
            };
            assert_eq!(account.harness(), id);
            let launch = build_launch_with(Some(id), custom, Path::new(""), any).unwrap();
            if id == "custom" {
                assert_eq!(launch.program, Path::new("bin").join("opencode"));
                assert_eq!(launch.args, ["acp"]);
                continue;
            }
            let spec = BUILTIN_HARNESSES.iter().find(|s| s.id == id).unwrap();
            assert_eq!(launch.name, spec.name);
            // The presence of another ACP agent or a custom command is never a substitute.
            for find in [adapter_only as fn(&str) -> Option<PathBuf>, opencode_only, lookalikes_only] {
                let result = build_launch_with(Some(id), custom, Path::new(""), find);
                assert_eq!(result.is_ok(), available(spec, find), "{vendor}");
            }
        }
        assert_eq!(found.len(), murmur_core::ACCOUNT_VENDORS.len());
        for id in ["custom", "claude-code", "unknown", ""] {
            assert!(!account_installed(id, None), "{id}");
        }
        for cmd in [None, Some(" "), Some("missing --acp")] {
            assert!(!account_harnesses_with(cmd, opencode_only).any(|(vendor, _)| vendor == "custom"));
        }
    }

    #[test]
    fn listing_matches_launch_for_every_adapter() {
        let mut ids = std::collections::HashSet::new();
        for spec in BUILTIN_HARNESSES {
            assert!(!spec.id.is_empty() && ids.insert(spec.id));
            assert!(!spec.adapter_bins.is_empty() && spec.adapter_bins.iter().all(|bin| !bin.is_empty()));
            assert!(spec.args.iter().all(|arg| !arg.is_empty()));
        }
        for find in [any as fn(&str) -> Option<PathBuf>, cli_only, adapter_only, opencode_only, lookalikes_only] {
            for row in list_harnesses_with(None, find) {
                let launch = build_launch_with(Some(row.id), None, Path::new(""), find);
                assert_eq!(launch.is_ok(), row.installed, "{}", row.id);
            }
        }
    }

    #[test]
    fn incomplete_claude_install_and_missing_custom_command_are_unavailable() {
        fn partial(bin: &str) -> Option<PathBuf> {
            (bin == "claude-agent-acp").then(|| PathBuf::from(bin))
        }
        let cmd = Some("missing-adapter --acp");
        let rows = list_harnesses_with(cmd, partial);
        for id in ["claude-code", "custom"] {
            assert!(!rows.iter().find(|row| row.id == id).unwrap().installed);
            assert!(build_launch_with(Some(id), cmd, Path::new(""), partial).is_err());
        }
        assert!(build_launch_with(None, cmd, Path::new(""), partial).is_err());
        let launch = build_launch_with(Some("custom"), Some("  bridge   --acp  stdio "), Path::new(""), any).unwrap();
        assert_eq!(launch.program, Path::new("bin").join("bridge"));
        assert_eq!(launch.args, ["--acp", "stdio"]);
    }

    #[test]
    fn similar_programs_do_not_count_as_installed() {
        let found = list_harnesses_with(None, lookalikes_only);
        assert!(found.iter().all(|h| !h.installed), "{found:?}");
    }

    #[test]
    fn opencode_and_poe_ask_first() {
        for (id, only_poe) in [("opencode", false), ("poe", true)] {
            let launch = build_launch_with(Some(id), None, Path::new(""), opencode_only).unwrap();
            let [(name, value)] = &launch.env[..] else { panic!("{:?}", launch.env) };
            assert_eq!(name, "OPENCODE_CONFIG_CONTENT");
            let config: serde_json::Value = serde_json::from_str(value).unwrap();
            for rules in [&config, &config["agent"]["build"], &config["agent"]["plan"]] {
                assert_eq!(rules["permission"]["*"], "ask");
                assert!(rules["permission"].get("bash").is_none());
            }
            assert_eq!(config.get("enabled_providers").is_some(), only_poe);
        }
        let default = build_launch_with(None, None, Path::new(""), opencode_only).unwrap();
        assert_eq!(default.name, "OpenCode");
    }
}
