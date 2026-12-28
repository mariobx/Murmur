//! Local profile references. Only the vendor opens its home or performs sign-in.
use crate::AppConfig;
use serde::{Deserialize, Serialize};
use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Command;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AgentAccount {
    pub name: String,
    pub vendor: String,
    pub project: PathBuf,
    pub home: PathBuf,
}

/// Native profile directories. HOME means a dedicated home for this child process,
/// not a vendor guarantee about credentials held by the OS or a running service.
pub const ACCOUNT_VENDORS: &[(&str, &str, &str)] = &[
    ("codex", "Codex", "CODEX_HOME"),
    ("claude", "Claude Code", "CLAUDE_CONFIG_DIR"),
    ("antigravity", "Google Antigravity", "HOME"),
    ("gemini-cli", "Google Gemini CLI", "GEMINI_CLI_HOME"),
    ("kimi", "Kimi Code", "KIMI_SHARE_DIR"),
    ("deepseek", "DeepSeek CLI", "HOME"),
    ("hermes", "Hermes", "HERMES_HOME"),
    ("opencode", "OpenCode", "XDG_DATA_HOME"),
    ("poe", "Poe via OpenCode", "XDG_DATA_HOME"),
    ("cursor", "Cursor Agent", "HOME"),
    ("minimax", "MiniMax CLI", "HOME"),
    ("qwen-code", "Qwen Code", "QWEN_HOME"),
    ("glm", "GLM / Z.ai", "HOME"),
    ("grok", "Grok CLI", "GROK_HOME"),
    ("mistral", "Mistral Vibe", "VIBE_HOME"),
    ("goose", "Goose", "GOOSE_PATH_ROOT"),
    ("aider", "Aider", "HOME"),
    ("cline", "Cline", "CLINE_DIR"),
    ("roo", "Roo Code (legacy)", "HOME"),
    ("amp", "Amp", "HOME"),
    ("droid", "Droid", "HOME"),
    ("auggie", "Augment Auggie", "HOME"),
    ("kiro", "Kiro CLI", "KIRO_HOME"),
    ("custom", "Custom ACP", "HOME"),
];

fn selector(vendor: &str) -> Option<&'static str> {
    ACCOUNT_VENDORS.iter().find(|v| v.0 == vendor).map(|v| v.2)
}

/// A reference to an existing provider connection. No URL or key is copied here.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ApiAccount {
    pub name: String,
    pub project: PathBuf,
    pub connection: String,
    pub model: String,
}

#[derive(Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
struct Registry {
    accounts: Vec<AgentAccount>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    api_accounts: Vec<ApiAccount>,
}

impl Registry {
    fn count(&self, project: &Path, name: &str) -> usize {
        self.accounts.iter().map(|a| (&a.project, &a.name))
            .chain(self.api_accounts.iter().map(|a| (&a.project, &a.name)))
            .filter(|(p, n)| *p == project && n.eq_ignore_ascii_case(name)).count()
    }

    fn check_new(&self, project: &Path, name: &str) -> Result<(), String> {
        if !valid_name(name) {
            return Err("Use 1–40 ASCII letters or digits, with optional underscores or dashes after the first character.".into());
        }
        if self.count(project, name) != 0 {
            return Err("That account name already exists in this project.".into());
        }
        Ok(())
    }
}

fn valid_name(name: &str) -> bool {
    name.len() <= 40
        && name.as_bytes().first().is_some_and(u8::is_ascii_alphanumeric)
        && name.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
}

fn directory(path: &Path) -> Result<PathBuf, String> {
    if !path.is_absolute() || !path.is_dir() {
        return Err("Use an absolute path to an existing folder.".into());
    }
    path.canonicalize().map_err(|_| "Cannot open that folder.".into())
}

fn registry() -> PathBuf {
    AppConfig::default_config_path().with_file_name("agent-accounts.toml")
}

fn read(path: &Path) -> Result<Registry, String> {
    match fs::read_to_string(path) {
        Ok(raw) => toml::from_str(&raw).map_err(|_| "Invalid agent-accounts.toml.".into()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Registry::default()),
        Err(_) => Err("Cannot read agent-accounts.toml.".into()),
    }
}

impl AgentAccount {
    pub fn harness(&self) -> &str {
        if self.vendor == "claude" { "claude-code" } else { &self.vendor }
    }

    pub fn load() -> Result<Vec<Self>, String> {
        Ok(read(&registry())?.accounts)
    }

    pub fn save(&self) -> Result<(), String> {
        self.update(&registry(), false)
    }

    pub fn remove(&self) -> Result<(), String> {
        self.update(&registry(), true)
    }

    fn update(&self, path: &Path, remove: bool) -> Result<(), String> {
        edit(path, |data| {
            if remove {
                // A missing directory must not prevent revocation.
                data.accounts.retain(|entry| entry != self);
                return Ok(());
            }
            let project = directory(&self.project)?;
            data.check_new(&project, &self.name)?;
            let home = directory(&self.home)?;
            selector(&self.vendor).ok_or("Unknown agent vendor.")?;
            for other in data.accounts.iter().filter(|a| a.project == project) {
                let same_vendor = other.vendor == self.vendor ||
                    (selector(&self.vendor) == Some("XDG_DATA_HOME")
                     && selector(&other.vendor) == Some("XDG_DATA_HOME"));
                if same_vendor && other.home == home {
                    return Err("This profile is already connected to the project.".into());
                }
            }
            data.accounts.push(Self { project, home, ..self.clone() });
            Ok(())
        })
    }

    /// Use a single snapshot for the picker, even when many profiles share a vendor.
    pub fn for_project(project: &Path) -> Result<(Vec<Self>, Vec<ApiAccount>), String> {
        let path = directory(project)?;
        let data = read(&registry())?;
        let eligible = |folder: &Path, name: &str| folder == path && data.count(&path, name) == 1;
        let agents = data.accounts.iter().filter(|a| eligible(&a.project, &a.name)
            && valid_name(&a.name) && selector(&a.vendor).is_some()
            && directory(&a.home).is_ok_and(|home| home == a.home)).cloned().collect();
        let api = data.api_accounts.iter().filter(|a| eligible(&a.project, &a.name)
            && a.validate().is_ok()).cloned().collect();
        Ok((agents, api))
    }

    pub fn resolve(project: &Path, vendor: &str, name: &str) -> Result<Self, String> {
        let project = directory(project)?;
        let data = read(&registry())?;
        if data.count(&project, name) != 1 {
            return Err("Choose one registered account for this project.".into());
        }
        let a = data.accounts.into_iter()
            .find(|a| a.project == project && a.name.eq_ignore_ascii_case(name))
            .ok_or("Account not enabled for this agent.")?;
        if a.vendor != vendor || !valid_name(name) || selector(vendor).is_none()
            || directory(&a.home)? != a.home
        {
            return Err("Account is ambiguous or unavailable for this vendor and project.".into());
        }
        Ok(a)
    }

    /// Apply only to the launched process. Never change a running client's active login.
    pub fn apply(&self, command: &mut Command) {
        for key in [
            "ANTHROPIC_API_KEY", "ANTHROPIC_AUTH_TOKEN", "ANTHROPIC_BASE_URL",
            "CLAUDE_CODE_OAUTH_TOKEN", "CLAUDE_CODE_OAUTH_TOKEN_FILE_DESCRIPTOR",
            "CLAUDE_CODE_USE_BEDROCK", "CLAUDE_CODE_USE_VERTEX", "CLAUDE_CODE_USE_FOUNDRY",
            "OPENAI_API_KEY", "OPENAI_BASE_URL", "CODEX_API_KEY", "OPENAI_ORG_ID",
            "OPENAI_PROJECT_ID", "OPENCODE_AUTH_CONTENT", "OPENCODE_DB", "OPENCODE_CONFIG",
            "OPENCODE_CONFIG_CONTENT", "OPENCODE_CONFIG_DIR", "HERMES_PROFILE",
            "GEMINI_API_KEY", "GOOGLE_API_KEY", "GOOGLE_APPLICATION_CREDENTIALS",
            "GOOGLE_GENAI_USE_VERTEXAI", "GOOGLE_CLOUD_PROJECT", "CLOUDSDK_CONFIG",
            "KIMI_API_KEY", "KIMI_BASE_URL", "MOONSHOT_API_KEY", "DEEPSEEK_API_KEY",
            "CURSOR_API_KEY", "MINIMAX_API_KEY", "DASHSCOPE_API_KEY", "ZAI_API_KEY",
            "ZHIPU_API_KEY", "XAI_API_KEY", "MISTRAL_API_KEY", "POE_API_KEY",
            "OPENROUTER_API_KEY", "AMP_API_KEY", "FACTORY_API_KEY", "AUGMENT_SESSION_AUTH",
            "NOUS_API_KEY", "AZURE_OPENAI_API_KEY", "AWS_PROFILE", "AWS_ACCESS_KEY_ID",
            "AWS_SECRET_ACCESS_KEY", "AWS_SESSION_TOKEN", "AWS_CONFIG_FILE", "AWS_SHARED_CREDENTIALS_FILE",
        ] {
            command.env_remove(key);
        }
        // Include future BYOK presets without depending on the static list above.
        for preset in crate::default_provider_presets() {
            for key in preset.env_keys { command.env_remove(key); }
        }
        let Some(variable) = selector(&self.vendor) else { return };
        // A wrapper may run another agent. Clear inherited profile overrides first.
        for &(_, _, key) in ACCOUNT_VENDORS {
            if !matches!(key, "HOME" | "XDG_DATA_HOME") {
                command.env_remove(key);
            }
        }
        if variable == "HOME" {
            for (key, relative) in [
                ("USERPROFILE", ""), ("XDG_CONFIG_HOME", ".config"), ("XDG_DATA_HOME", ".local/share"),
                ("XDG_STATE_HOME", ".local/state"), ("XDG_CACHE_HOME", ".cache"),
                ("APPDATA", "AppData/Roaming"), ("LOCALAPPDATA", "AppData/Local"),
            ] {
                command.env(key, self.home.join(relative));
            }
            for key in ["CURSOR_CONFIG_DIR", "FACTORY_HOME", "AUGMENT_CONFIG_DIR"] {
                command.env_remove(key);
            }
        }
        command.env(variable, &self.home).env("MURMUR_ACCOUNT", &self.name);
    }
}

impl ApiAccount {
    pub fn load() -> Result<Vec<Self>, String> {
        Ok(read(&registry())?.api_accounts)
    }

    pub fn target(&self) -> String {
        format!("{}/{}", self.connection, self.model)
    }

    fn validate(&self) -> Result<(), String> {
        let id = self.connection.to_ascii_lowercase();
        if !valid_name(&self.name) || id.is_empty() || id == "thisbe"
            || id.ends_with("-cli") || id.ends_with("-acp") || id.contains('/')
            || id.chars().any(char::is_control) || id.trim() != id
            || self.model.trim().is_empty() || self.model.trim() != self.model
            || self.model.chars().any(char::is_control)
        {
            return Err("Choose a provider connection and a specific model.".into());
        }
        Ok(())
    }

    pub fn save(&self) -> Result<(), String> {
        self.update(&registry(), false)
    }

    pub fn remove(&self) -> Result<(), String> {
        self.update(&registry(), true)
    }

    fn update(&self, path: &Path, remove: bool) -> Result<(), String> {
        edit(path, |data| {
            if remove {
                data.api_accounts.retain(|a| a != self);
                return Ok(());
            }
            let project = directory(&self.project)?;
            data.check_new(&project, &self.name)?;
            self.validate()?;
            if data.api_accounts.iter().any(|a| a.project == project
                && a.connection.eq_ignore_ascii_case(&self.connection) && a.model == self.model)
            {
                return Err("This connection and model are already registered for the project.".into());
            }
            data.api_accounts.push(Self { project, ..self.clone() });
            Ok(())
        })
    }

    pub fn resolve(project: &Path, name: &str, target: &str) -> Result<Self, String> {
        let project = directory(project)?;
        let data = read(&registry())?;
        if data.count(&project, name) != 1 {
            return Err("Account unavailable for this project.".into());
        }
        let a = data.api_accounts.into_iter().find(|a| a.project == project
            && a.name.eq_ignore_ascii_case(name) && a.target() == target)
            .ok_or("Select the exact model listed for this account.")?;
        a.validate()?;
        Ok(a)
    }
}

fn edit(path: &Path, change: impl FnOnce(&mut Registry) -> Result<(), String>) -> Result<(), String> {
    let parent = path.parent().ok_or("Missing settings directory.")?;
    fs::create_dir_all(parent).map_err(|_| "Cannot create settings directory.")?;
    let lock = File::options().create(true).truncate(false).write(true)
        .open(path.with_extension("lock")).map_err(|_| "Cannot open account settings lock.")?;
    lock.try_lock().map_err(|_| "Another window is updating accounts. Retry.")?;
    let mut data = read(path)?;
    change(&mut data)?;
    let text = toml::to_string_pretty(&data).map_err(|_| "Cannot encode account settings.")?;
    let mut tmp = tempfile::NamedTempFile::new_in(parent).map_err(|_| "Cannot create settings file.")?;
    tmp.write_all(text.as_bytes()).and_then(|_| tmp.as_file().sync_all())
        .map_err(|_| "Cannot write account settings.")?;
    tmp.persist(path).map_err(|_| "Cannot replace account settings.")?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn account_registry_rejects_collisions_and_never_edits_a_vendor_directory() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("agent-accounts.toml");
        let home = dir.path().join("home");
        fs::create_dir(&home).unwrap();
        let a = AgentAccount { name: "Work".into(), vendor: "codex".into(),
            project: dir.path().to_owned(), home: home.clone() };
        a.update(&file, false).unwrap();
        let mut b = a.clone();
        b.name = "other".into();
        assert!(b.update(&file, false).is_err());
        b.vendor = "claude".into();
        b.name = "work".into();
        assert!(b.update(&file, false).is_err());
        b.project = home.clone();
        b.update(&file, false).unwrap();
        let rows = read(&file).unwrap().accounts;
        assert_eq!(rows.len(), 2);
        fs::remove_dir(&home).unwrap();
        rows[0].update(&file, true).unwrap();
        assert_eq!(read(&file).unwrap().accounts, rows[1..]);
        fs::write(&file, "broken").unwrap();
        assert!(a.update(&file, true).is_err());
        assert_eq!(fs::read_to_string(file).unwrap(), "broken");
    }

    #[test]
    fn legacy_profile_and_api_registrations_share_one_namespace() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("accounts.toml");
        let project = dir.path().canonicalize().unwrap();
        let native = AgentAccount {
            name: "Lead".into(), vendor: "codex".into(),
            project: project.clone(), home: project.clone(),
        };
        fs::write(&file, format!("[[accounts]]\n{}", toml::to_string(&native).unwrap())).unwrap();
        let mut api = ApiAccount {
            name: "lead".into(), project, connection: "kimi-2".into(), model: "org/model".into(),
        };
        assert!(api.update(&file, false).is_err());
        api.name = "review".into();
        api.update(&file, false).unwrap();
        assert_eq!(api.target(), "kimi-2/org/model");
        let mut duplicate = native.clone();
        duplicate.name = "REVIEW".into();
        duplicate.vendor = "kimi".into();
        assert!(duplicate.update(&file, false).is_err());
        assert_eq!(read(&file).unwrap().accounts, std::slice::from_ref(&native));
        native.update(&file, true).unwrap();
        assert_eq!(read(&file).unwrap().api_accounts, [api.clone()]);
        api.update(&file, true).unwrap();
        assert!(read(&file).unwrap().api_accounts.is_empty());
        for invalid in ["thisbe", "KIMI-ACP", "codex-cli", "x/y", ""] {
            api.connection = invalid.to_string();
            assert!(api.update(&file, false).is_err());
        }
    }

    #[test]
    fn named_profiles_override_only_the_child_and_clear_other_selectors() {
        for &(vendor, _, selector) in ACCOUNT_VENDORS {
            let profile = AgentAccount {
                name: "review".into(), vendor: vendor.into(),
                project: "project".into(), home: "isolated".into(),
            };
            let mut child = Command::new("unused");
            child.env("CODEX_HOME", "inherited").env("KIMI_API_KEY", "unused");
            profile.apply(&mut child);
            for preset in crate::default_provider_presets() {
                for key in preset.env_keys {
                    assert!(child.get_envs().any(|(k, v)| k == key.as_str() && v.is_none()));
                }
            }
            let env = child.get_envs().collect::<std::collections::HashMap<_, _>>();
            let value = |key: &str| env.get(std::ffi::OsStr::new(key)).copied().flatten();
            assert_eq!(value(selector), Some(profile.home.as_os_str()), "{vendor}");
            assert_eq!(value("KIMI_API_KEY"), None);
            if vendor != "codex" {
                assert_eq!(value("CODEX_HOME"), None);
            }
        }
    }

    #[test]
    fn validate_account_labels() {
        for name in ["", ".x", "../test", "work/2", "x@y", "work team", "-work", &"a".repeat(41)] {
            assert!(!valid_name(name));
        }
        assert!(valid_name("Work_2-a"));
    }
}
