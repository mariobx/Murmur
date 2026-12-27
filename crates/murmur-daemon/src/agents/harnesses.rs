#![forbid(unsafe_code)]

use std::path::{Path, PathBuf};

use murmur_core::list_secret_env_keys;
use serde::Serialize;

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
        id: "poe",
        name: "Poe",
        vendor: "Poe",
        adapter_bins: &["poe-acp", "poe"],
        args: &["acp"],
        install_hint: "Install a Poe ACP adapter or set custom_acp_command in config.toml",
    },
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
        args: &["--experimental-acp"],
        install_hint: "npm install -g @google/gemini-cli",
    },
    HarnessSpec {
        id: "antigravity",
        name: "Antigravity",
        vendor: "Google",
        adapter_bins: &["agy", "antigravity"],
        args: &["acp"],
        install_hint: "Install Google Antigravity CLI",
    },
    HarnessSpec {
        id: "cursor",
        name: "Cursor Agent",
        vendor: "Cursor",
        adapter_bins: &["cursor-agent", "cursor"],
        args: &["acp"],
        install_hint: "Install Cursor CLI",
    },
    HarnessSpec {
        id: "kimi",
        name: "Kimi Code",
        vendor: "Moonshot",
        adapter_bins: &["kimi-acp", "kimi"],
        args: &["acp"],
        install_hint: "Install Kimi Code CLI",
    },
    HarnessSpec {
        id: "deepseek",
        name: "DeepSeek CLI",
        vendor: "DeepSeek",
        adapter_bins: &["deepseek-acp", "deepseek"],
        args: &["acp"],
        install_hint: "Install DeepSeek ACP adapter",
    },
    HarnessSpec {
        id: "minimax",
        name: "MiniMax CLI",
        vendor: "MiniMax",
        adapter_bins: &["minimax-acp", "minimax"],
        args: &["acp"],
        install_hint: "Install MiniMax ACP adapter",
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
        adapter_bins: &["glm-acp", "glm"],
        args: &["acp"],
        install_hint: "Install GLM ACP adapter",
    },
    HarnessSpec {
        id: "grok",
        name: "Grok CLI",
        vendor: "xAI",
        adapter_bins: &["grok-acp", "grok"],
        args: &["acp"],
        install_hint: "Install Grok ACP adapter",
    },
    HarnessSpec {
        id: "mistral",
        name: "Mistral Vibe",
        vendor: "Mistral",
        adapter_bins: &["vibe-acp", "vibe"],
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
        adapter_bins: &["aider-acp", "aider"],
        args: &["acp"],
        install_hint: "Install Aider ACP adapter",
    },
    HarnessSpec {
        id: "cline",
        name: "Cline",
        vendor: "Cline",
        adapter_bins: &["cline-acp", "cline"],
        args: &["acp"],
        install_hint: "Install Cline ACP adapter",
    },
    HarnessSpec {
        id: "roo",
        name: "Roo Code",
        vendor: "Roo",
        adapter_bins: &["roo-acp", "roo"],
        args: &["acp"],
        install_hint: "Install Roo Code ACP adapter",
    },
    HarnessSpec {
        id: "amp",
        name: "Amp",
        vendor: "Sourcegraph",
        adapter_bins: &["amp-acp", "amp"],
        args: &["acp"],
        install_hint: "Install Amp CLI",
    },
    HarnessSpec {
        id: "droid",
        name: "Droid",
        vendor: "Factory",
        adapter_bins: &["droid-acp", "droid"],
        args: &["acp"],
        install_hint: "Install Factory Droid CLI",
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
            let installed = spec
                .adapter_bins
                .iter()
                .any(|bin| find(bin).is_some());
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
            installed: true,
            install_hint: "Configured via custom_acp_command in config.toml",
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
            let program = find(prog).unwrap_or_else(|| PathBuf::from(prog));
            let env_remove = list_secret_env_keys(secrets_env);

            Ok(Launch {
                name: "Custom ACP",
                program,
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

            let (bin_name, program) = spec
                .adapter_bins
                .iter()
                .find_map(|bin| find(bin).map(|p| (*bin, p)))
                .ok_or_else(|| {
                    format!(
                        "harness '{}' is not installed. {}",
                        spec.name, spec.install_hint
                    )
                })?;

            let mut args: Vec<String> = spec.args.iter().map(|s| (*s).to_string()).collect();
            if bin_name.ends_with("-acp") {
                args.retain(|a| a != "acp");
            }

            let env_remove = list_secret_env_keys(secrets_env);

            Ok(Launch {
                name: spec.name,
                program,
                args,
                env: Vec::new(),
                env_remove,
                session_meta: Default::default(),
                ask_mode: None,
                approve_all: false,
            })
        }
        None => {
            for spec in BUILTIN_HARNESSES {
                if spec
                    .adapter_bins
                    .iter()
                    .any(|bin| find(bin).is_some())
                {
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
}
