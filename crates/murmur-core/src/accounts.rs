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

#[derive(Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Registry {
    accounts: Vec<AgentAccount>,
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
        let parent = path.parent().ok_or("Missing settings directory.")?;
        fs::create_dir_all(parent).map_err(|_| "Cannot create settings directory.")?;
        let lock = File::options().create(true).truncate(false).write(true)
            .open(path.with_extension("lock")).map_err(|_| "Cannot open account settings lock.")?;
        lock.try_lock().map_err(|_| "Another window is updating accounts. Retry.")?;
        let mut data = read(path)?;
        if remove {
            // Removing a stale registration must still work after a folder was deleted.
            data.accounts.retain(|entry| entry != self);
        } else {
            if !valid_name(&self.name) {
                return Err("Use 1–40 letters or digits, with optional internal underscores or dashes.".into());
            }
            if !matches!(self.vendor.as_str(), "codex" | "claude" | "hermes" | "opencode") {
                return Err("This vendor has no profile selector.".into());
            }
            let project = directory(&self.project)?;
            let home = directory(&self.home)?;
            for other in data.accounts.iter().filter(|a| a.project == project) {
                if other.name.eq_ignore_ascii_case(&self.name) {
                    return Err("That account name already exists in this project.".into());
                }
                if other.vendor == self.vendor && other.home == home {
                    return Err("This profile is already connected to the project.".into());
                }
            }
            data.accounts.push(Self { project, home, ..self.clone() });
        }
        let text = toml::to_string_pretty(&data).map_err(|_| "Cannot encode account settings.")?;
        let mut tmp = tempfile::NamedTempFile::new_in(parent).map_err(|_| "Cannot create settings file.")?;
        tmp.write_all(text.as_bytes()).and_then(|_| tmp.as_file().sync_all())
            .map_err(|_| "Cannot write account settings.")?;
        tmp.persist(path).map_err(|_| "Cannot replace account settings.")?;
        Ok(())
    }

    pub fn resolve(project: &Path, vendor: &str, name: &str) -> Result<Self, String> {
        let project = directory(project)?;
        let mut matches = Self::load()?.into_iter()
            .filter(|a| a.project == project && a.name.eq_ignore_ascii_case(name));
        let a = matches.next().ok_or("Account not enabled for this project.")?;
        if matches.next().is_some() || a.vendor != vendor || !valid_name(name)
            || !matches!(vendor, "codex" | "claude" | "hermes" | "opencode")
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
        ] {
            command.env_remove(key);
        }
        let variable = match self.vendor.as_str() {
            "claude" => "CLAUDE_CONFIG_DIR",
            "codex" => "CODEX_HOME",
            "hermes" => "HERMES_HOME",
            "opencode" => "XDG_DATA_HOME",
            _ => return,
        };
        command.env(variable, &self.home).env("MURMUR_ACCOUNT", &self.name);
    }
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
    fn validate_account_labels() {
        for name in ["", ".x", "../test", "work/2", "x@y", "work team", "-work", &"a".repeat(41)] {
            assert!(!valid_name(name));
        }
        assert!(valid_name("Work_2-a"));
    }
}
