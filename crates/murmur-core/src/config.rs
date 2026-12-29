use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};
use std::str::FromStr;

use serde::{Deserialize, Serialize};

use crate::error::{CoreError, CoreResult};
use crate::models::ModelRegistryEntry;

/// Wrapper for sensitive values such as API keys.
///
/// Always redacts its contents in `Debug` and `Display` output and intentionally
/// does not implement `Serialize` so secrets cannot accidentally be emitted in
/// TOML/JSON responses or logs.
#[derive(Clone, PartialEq, Eq)]
pub struct SecretString(String);

impl SecretString {
    pub fn new(value: impl Into<String>) -> Self {
        Self(value.into())
    }

    pub fn expose(&self) -> &str {
        &self.0
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

impl fmt::Debug for SecretString {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("SecretString([REDACTED])")
    }
}

impl fmt::Display for SecretString {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("[REDACTED]")
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum WakeLockMode {
    Always,
    OnInference,
    Off,
}

impl fmt::Display for WakeLockMode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let s = match self {
            Self::Always => "always",
            Self::OnInference => "on-inference",
            Self::Off => "off",
        };
        f.write_str(s)
    }
}

impl FromStr for WakeLockMode {
    type Err = CoreError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "always" => Ok(Self::Always),
            "on-inference" | "on_inference" | "inference" => Ok(Self::OnInference),
            "off" | "disabled" | "none" => Ok(Self::Off),
            other => Err(CoreError::InvalidConfig(format!(
                "invalid wake_lock mode '{other}' (expected: always, on-inference, off)"
            ))),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RemoteProtocol {
    #[default]
    OpenAi,
    Anthropic,
    Gemini,
}

impl RemoteProtocol {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::OpenAi => "openai",
            Self::Anthropic => "anthropic",
            Self::Gemini => "gemini",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::OpenAi => "OpenAI",
            Self::Anthropic => "Anthropic",
            Self::Gemini => "Gemini",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemoteNode {
    pub name: String,
    pub url: String,
    #[serde(default)]
    pub ephemeral: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api_key_env: Option<String>,
    #[serde(default)]
    pub protocol: RemoteProtocol,
}

impl RemoteNode {
    /// Returns the base URL normalized without trailing slashes or a trailing `/v1`
    /// segment, so callers can safely append `/v1/models` or `/v1/chat/completions`
    /// whether the configured URL is `http://host:11435` or `http://127.0.0.1:8000/v1`.
    pub fn api_base_url(&self) -> String {
        let trimmed = self.url.trim().trim_end_matches('/');
        if let Some(stripped) = trimmed.strip_suffix("/v1") {
            stripped.trim_end_matches('/').to_string()
        } else {
            trimmed.to_string()
        }
    }

    /// Builds an OpenAI-compatible sub-path URL (e.g. `"/chat/completions"` or `"/models"`),
    /// preserving custom non-`/v1` API roots like Google Gemini's `/v1beta/openai`.
    pub fn openai_endpoint_url(&self, sub_path: &str) -> String {
        let sub = sub_path.trim_start_matches('/');
        let trimmed = self.url.trim().trim_end_matches('/');
        if trimmed.is_empty() {
            return String::new();
        }
        let lower = trimmed.to_ascii_lowercase();
        if ["/openai", "/endpoints/openapi", "/paas/v4"]
            .iter().any(|root| lower.ends_with(root))
        {
            format!("{trimmed}/{sub}")
        } else {
            let base = self.api_base_url();
            format!("{base}/v1/{sub}")
        }
    }

    /// Returns the inferred protocol, upgrading automatically if a user configures
    /// `https://api.anthropic.com` without explicitly setting `protocol = "anthropic"`.
    pub fn effective_protocol(&self) -> RemoteProtocol {
        if self.protocol != RemoteProtocol::OpenAi {
            return self.protocol;
        }
        let lower = self.url.trim().to_ascii_lowercase();
        if lower.contains("api.anthropic.com") {
            RemoteProtocol::Anthropic
        } else if lower.contains("generativelanguage.googleapis.com") && !lower.contains("/openai")
        {
            RemoteProtocol::Gemini
        } else {
            RemoteProtocol::OpenAi
        }
    }
}

fn invalid(err: impl std::fmt::Display) -> CoreError {
    CoreError::InvalidConfig(err.to_string())
}

/// Applies `change` to the text of the file at `path`, so comments and unknown settings survive.
/// Writes only if `change` reports one and the result is still a valid configuration.
fn edit_file(
    path: &Path,
    change: impl FnOnce(&mut toml_edit::DocumentMut) -> CoreResult<bool>,
) -> CoreResult<bool> {
    let raw = match fs::read_to_string(path) {
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => String::new(),
        raw => raw?,
    };
    let mut file: toml_edit::DocumentMut = raw.parse().map_err(invalid)?;
    if !change(&mut file)? {
        return Ok(false);
    }
    let text = file.to_string();
    toml::from_str::<AppConfig>(&text)?;
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::write(path, text)?;
    Ok(true)
}

/// Keeps a comment behind the value.
fn set_value(table: &mut dyn toml_edit::TableLike, key: &str, mut value: toml_edit::Value) {
    match table.get_mut(key).and_then(toml_edit::Item::as_value_mut) {
        Some(old) => {
            *value.decor_mut() = old.decor().clone();
            *old = value;
        }
        None => {
            table.insert(key, toml_edit::value(value));
        }
    }
}

fn new_node_list() -> toml_edit::Item {
    toml_edit::Item::ArrayOfTables(toml_edit::ArrayOfTables::new())
}

fn is_node(table: &dyn toml_edit::TableLike, name: &str) -> bool {
    table.get("name").and_then(toml_edit::Item::as_str)
        .is_some_and(|own| own.trim().eq_ignore_ascii_case(name.trim()))
}

fn update_node(table: &mut dyn toml_edit::TableLike, fresh: &toml_edit::DocumentMut) {
    for (key, value) in fresh.iter() {
        if let Some(value) = value.as_value() {
            set_value(table, key, value.clone());
        }
    }
    if !fresh.contains_key("api_key_env") {
        table.remove("api_key_env");
    }
}

/// Raw entry format for an optional external dynamic `nodes.json` file.
#[derive(Debug, Clone, Deserialize)]
struct DynamicNodeFileEntry {
    name: String,
    url: String,
    #[serde(default)]
    kind: String,
    #[serde(default)]
    ephemeral: Option<bool>,
    #[serde(default)]
    api_key_env: Option<String>,
    #[serde(default)]
    protocol: RemoteProtocol,
}

/// Loads read-only dynamic remote nodes from an optional `nodes.json` file.
/// Missing or unreadable files are a clean no-op (returns empty Vec).
pub fn load_dynamic_nodes(path: &Path) -> Vec<RemoteNode> {
    let Ok(raw) = fs::read_to_string(path) else {
        return Vec::new();
    };
    let Ok(entries) = serde_json::from_str::<Vec<DynamicNodeFileEntry>>(&raw) else {
        return Vec::new();
    };
    entries
        .into_iter()
        .filter_map(|e| {
            let name = e.name.trim().to_string();
            let url = trim_trailing_slashes(&e.url);
            if name.is_empty() || url.is_empty() {
                return None;
            }
            let ephemeral = e
                .ephemeral
                .unwrap_or_else(|| e.kind.trim().eq_ignore_ascii_case("ephemeral"));
            let api_key_env = e
                .api_key_env
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty());
            Some(RemoteNode {
                name,
                url,
                ephemeral,
                api_key_env,
                protocol: e.protocol,
            })
        })
        .collect()
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct BackendConfig {
    pub ollama_url: String,
    pub lmstudio_url: String,
    pub llama_server_url: String,
    pub vllm_url: String,
    pub sglang_url: String,
    pub mlx_url: String,
    pub unsloth_url: String,
    pub strata_url: String,
}

impl Default for BackendConfig {
    fn default() -> Self {
        Self {
            ollama_url: "http://127.0.0.1:11434".to_string(),
            lmstudio_url: "http://127.0.0.1:1234".to_string(),
            llama_server_url: "http://127.0.0.1:8080".to_string(),
            vllm_url: "http://127.0.0.1:8000".to_string(),
            sglang_url: "http://127.0.0.1:30000".to_string(),
            mlx_url: "http://127.0.0.1:8081".to_string(),
            unsloth_url: "http://127.0.0.1:8888".to_string(),
            strata_url: "http://127.0.0.1:11436".to_string(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct StorageConfig {
    pub db_path: PathBuf,
    pub benchmarks_path: PathBuf,
    pub coding_evals_path: PathBuf,
    pub model_profiles_path: PathBuf,
    pub dynamic_nodes_path: PathBuf,
    pub raw_retention_days: u32,
    pub rollup_retention_days: u32,
    pub trace_retention_days: u32,
    pub trace_max_rows: usize,
}

impl Default for StorageConfig {
    fn default() -> Self {
        let base = dirs::data_local_dir()
            .unwrap_or_else(|| PathBuf::from("."))
            .join("murmur");
        Self {
            db_path: base.join("telemetry_history.sqlite3"),
            benchmarks_path: base.join("model_benchmarks.json"),
            coding_evals_path: base.join("coding_evals.jsonl"),
            model_profiles_path: base.join("model_profiles.json"),
            dynamic_nodes_path: base.join("nodes.json"),
            raw_retention_days: 7,
            rollup_retention_days: 365,
            trace_retention_days: 30,
            trace_max_rows: 50_000,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct UiConfig {
    pub accent_preset: String,
    pub reduce_transparency: bool,
    pub reduce_motion: bool,
    pub glass_tint: f32,
    pub setup_completed: bool,
}

impl Default for UiConfig {
    fn default() -> Self {
        Self {
            accent_preset: "oled".to_string(),
            reduce_transparency: false,
            reduce_motion: false,
            glass_tint: 0.35,
            setup_completed: false,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AppConfig {
    pub host: String,
    pub port: u16,
    /// Extra web origins (e.g. `https://chat.example.com`) whose pages may call the gateway and
    /// read the API. Loopback origins are always allowed.
    pub allowed_origins: Vec<String>,
    /// Serve the app at `/app/`. Needs a daemon built with the `web-ui` feature.
    pub web_ui: bool,
    /// Let the app start coding agents and talk to them. Also needs a token, created with
    /// `murmurd --new-agent-token`.
    pub agent_control: bool,
    /// Optional custom ACP adapter command (e.g. `my-adapter --acp`) for harnesses not built in.
    pub custom_acp_command: Option<String>,
    pub backends: BackendConfig,
    pub models_dir: Option<PathBuf>,
    pub secrets_env_path: PathBuf,
    #[serde(default)]
    pub extra_env_paths: Vec<PathBuf>,
    pub wake_lock: Option<WakeLockMode>,
    pub otlp_traces_endpoint: Option<String>,
    pub otlp_project_name: String,
    pub remote_nodes: Vec<RemoteNode>,
    pub storage: StorageConfig,
    pub ui: UiConfig,
    pub custom_aliases: Vec<ModelRegistryEntry>,
}

impl Default for AppConfig {
    fn default() -> Self {
        let secrets_env_path = dirs::config_dir()
            .unwrap_or_else(|| PathBuf::from(".config"))
            .join("murmur")
            .join("secrets.env");
        Self {
            host: "127.0.0.1".to_string(),
            port: 11435,
            allowed_origins: Vec::new(),
            web_ui: false,
            agent_control: false,
            custom_acp_command: None,
            backends: BackendConfig::default(),
            models_dir: None,
            secrets_env_path,
            extra_env_paths: Vec::new(),
            wake_lock: None,
            otlp_traces_endpoint: None,
            otlp_project_name: "murmur".to_string(),
            remote_nodes: Vec::new(),
            storage: StorageConfig::default(),
            ui: UiConfig::default(),
            custom_aliases: Vec::new(),
        }
    }
}

fn trim_trailing_slashes(url: &str) -> String {
    url.trim().trim_end_matches('/').to_string()
}

fn first_nonempty_env<F>(get_env: &F, primary: &str, fallback: Option<&str>) -> Option<String>
where
    F: Fn(&str) -> Option<String>,
{
    for key in std::iter::once(primary).chain(fallback) {
        if let Some(val) = get_env(key) {
            let trimmed = val.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_string());
            }
        }
    }
    None
}

impl AppConfig {
    pub fn default_config_path() -> PathBuf {
        dirs::config_dir()
            .unwrap_or_else(|| PathBuf::from(".config"))
            .join("murmur")
            .join("config.toml")
    }

    /// The key that programs on this machine need for agent control. `murmurd` creates it.
    pub fn agent_key_path() -> PathBuf {
        Self::default_config_path().with_file_name("agent-local.key")
    }

    pub fn normalize(&mut self) {
        self.host = self.host.trim().to_string();
        self.backends.ollama_url = trim_trailing_slashes(&self.backends.ollama_url);
        self.backends.lmstudio_url = trim_trailing_slashes(&self.backends.lmstudio_url);
        self.backends.llama_server_url = trim_trailing_slashes(&self.backends.llama_server_url);
        self.backends.vllm_url = trim_trailing_slashes(&self.backends.vllm_url);
        self.backends.sglang_url = trim_trailing_slashes(&self.backends.sglang_url);
        self.backends.mlx_url = trim_trailing_slashes(&self.backends.mlx_url);
        self.backends.unsloth_url = trim_trailing_slashes(&self.backends.unsloth_url);
        self.backends.strata_url = trim_trailing_slashes(&self.backends.strata_url);
        self.otlp_traces_endpoint = self
            .otlp_traces_endpoint
            .take()
            .map(|url| trim_trailing_slashes(&url))
            .filter(|url| !url.is_empty());
        let project = self.otlp_project_name.trim().to_string();
        self.otlp_project_name = if project.is_empty() {
            "murmur".to_string()
        } else {
            project
        };
        for node in &mut self.remote_nodes {
            node.name = node.name.trim().to_string();
            node.url = trim_trailing_slashes(&node.url);
            node.api_key_env = node
                .api_key_env
                .take()
                .map(|k| k.trim().to_string())
                .filter(|k| !k.is_empty());
        }
    }

    pub fn load_or_default(path: Option<&Path>) -> CoreResult<Self> {
        let cfg_path = path
            .map(Path::to_path_buf)
            .unwrap_or_else(Self::default_config_path);
        let mut cfg = if cfg_path.is_file() {
            let raw = fs::read_to_string(&cfg_path)?;
            toml::from_str::<Self>(&raw)?
        } else {
            Self::default()
        };
        cfg.apply_env_with(|key| std::env::var(key).ok())?;
        cfg.normalize();
        Ok(cfg)
    }

    pub fn apply_env_with<F>(&mut self, get_env: F) -> CoreResult<()>
    where
        F: Fn(&str) -> Option<String>,
    {
        if let Some(host) = first_nonempty_env(&get_env, "MURMUR_HOST", None) {
            self.host = host;
        }
        if let Some(port_s) = first_nonempty_env(&get_env, "MURMUR_PORT", None) {
            let port = port_s.parse::<u16>().map_err(|_| {
                CoreError::InvalidConfig(format!("invalid port value '{port_s}' in env"))
            })?;
            if port == 0 {
                return Err(CoreError::InvalidConfig(
                    "port must be between 1 and 65535".to_string(),
                ));
            }
            self.port = port;
        }
        if let Some(url) = first_nonempty_env(&get_env, "UNSLOTH_URL", None) {
            self.backends.unsloth_url = url;
        }
        if let Some(url) = first_nonempty_env(&get_env, "LLAMA_SERVER_URL", None) {
            self.backends.llama_server_url = url;
        }
        if let Some(url) = first_nonempty_env(&get_env, "STRATA_URL", None) {
            self.backends.strata_url = url;
        }
        if let Some(url) = first_nonempty_env(&get_env, "OLLAMA_URL", None) {
            self.backends.ollama_url = url;
        }
        if let Some(url) = first_nonempty_env(&get_env, "LMSTUDIO_URL", None) {
            self.backends.lmstudio_url = url;
        }
        if let Some(url) = first_nonempty_env(&get_env, "VLLM_URL", None) {
            self.backends.vllm_url = url;
        }
        if let Some(url) = first_nonempty_env(&get_env, "SGLANG_URL", None) {
            self.backends.sglang_url = url;
        }
        if let Some(url) = first_nonempty_env(&get_env, "MLX_URL", None) {
            self.backends.mlx_url = url;
        }
        if let Some(dir) = first_nonempty_env(&get_env, "MODELS_DIR", None) {
            self.models_dir = Some(PathBuf::from(dir));
        }
        if let Some(db_path) = first_nonempty_env(&get_env, "MURMUR_DB_PATH", None) {
            self.storage.db_path = PathBuf::from(db_path);
        }
        if let Some(bench_path) = first_nonempty_env(&get_env, "MURMUR_BENCHMARKS_PATH", None) {
            self.storage.benchmarks_path = PathBuf::from(bench_path);
        }
        if let Some(evals_path) = first_nonempty_env(&get_env, "MURMUR_CODING_EVALS_PATH", None) {
            self.storage.coding_evals_path = PathBuf::from(evals_path);
        }
        if let Some(profiles_path) =
            first_nonempty_env(&get_env, "MURMUR_MODEL_PROFILES_PATH", None)
        {
            self.storage.model_profiles_path = PathBuf::from(profiles_path);
        }
        if let Some(nodes_path) = first_nonempty_env(&get_env, "MURMUR_DYNAMIC_NODES_PATH", None)
        {
            self.storage.dynamic_nodes_path = PathBuf::from(nodes_path);
        }
        if let Some(env_path) = first_nonempty_env(&get_env, "MURMUR_SECRETS_ENV", None) {
            self.secrets_env_path = PathBuf::from(env_path);
        }
        if let Some(wl) = first_nonempty_env(&get_env, "MURMUR_WAKE_LOCK", None) {
            self.wake_lock = Some(wl.parse::<WakeLockMode>()?);
        }
        if let Some(ep) = first_nonempty_env(&get_env, "MURMUR_OTLP_ENDPOINT", None) {
            self.otlp_traces_endpoint = Some(ep);
        }
        if let Some(proj) = first_nonempty_env(&get_env, "MURMUR_OTLP_PROJECT", None) {
            self.otlp_project_name = proj;
        }
        if let Some(days) = first_nonempty_env(&get_env, "MURMUR_TRACE_RETENTION_DAYS", None) {
            let parsed: u32 = days.parse().map_err(|_| {
                CoreError::InvalidConfig(format!("invalid trace_retention_days '{days}'"))
            })?;
            self.storage.trace_retention_days = parsed;
        }
        if let Some(max_rows) = first_nonempty_env(&get_env, "MURMUR_TRACE_MAX_ROWS", None) {
            let parsed: usize = max_rows.parse().map_err(|_| {
                CoreError::InvalidConfig(format!("invalid trace_max_rows '{max_rows}'"))
            })?;
            self.storage.trace_max_rows = parsed;
        }
        self.normalize();
        Ok(())
    }

    pub fn save(&self, path: &Path) -> CoreResult<()> {
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            fs::create_dir_all(parent)?;
        }
        let body = toml::to_string_pretty(self)?;
        fs::write(path, body)?;
        Ok(())
    }

    /// Changes only `agent_control` in the file at `path`. Everything else in it stays as it is,
    /// and a file that cannot be read is left alone.
    pub fn save_agent_control(path: &Path, on: bool) -> CoreResult<()> {
        edit_file(path, |file| {
            set_value(file.as_table_mut(), "agent_control", on.into());
            Ok(true)
        })?;
        Ok(())
    }

    /// Adds or updates one entry of `remote_nodes` in the file at `path`, with the same care.
    pub fn save_remote_node(path: &Path, node: &RemoteNode) -> CoreResult<()> {
        let text = toml::to_string(node)?;
        let fresh: toml_edit::DocumentMut = text.parse().map_err(invalid)?;
        edit_file(path, |file| {
            let nodes = file.entry("remote_nodes").or_insert_with(new_node_list);
            if nodes.as_array().is_some_and(toml_edit::Array::is_empty) {
                *nodes = new_node_list();
            }
            if let Some(tables) = nodes.as_array_of_tables_mut() {
                let own = tables.iter().position(|table| is_node(table, &node.name));
                match own.and_then(|at| tables.get_mut(at)) {
                    Some(table) => update_node(table, &fresh),
                    None => tables.push(fresh.as_table().clone()),
                }
            } else if let Some(array) = nodes.as_array_mut() {
                let own = array.iter()
                    .position(|entry| entry.as_inline_table().is_some_and(|table| is_node(table, &node.name)));
                match own.and_then(|at| array.get_mut(at)?.as_inline_table_mut()) {
                    Some(table) => update_node(table, &fresh),
                    None => array.push(fresh.as_table().clone().into_inline_table()),
                }
            } else {
                return Err(CoreError::InvalidConfig("remote_nodes is not a list".into()));
            }
            Ok(true)
        })?;
        Ok(())
    }

    /// Removes the entry `name` from `remote_nodes` in the file at `path`, with the same care.
    /// Returns whether it was there.
    pub fn delete_remote_node(path: &Path, name: &str) -> CoreResult<bool> {
        edit_file(path, |file| {
            let Some(nodes) = file.get_mut("remote_nodes") else {
                return Ok(false);
            };
            let count = |nodes: &toml_edit::Item| match nodes {
                toml_edit::Item::ArrayOfTables(tables) => tables.len(),
                nodes => nodes.as_array().map_or(0, toml_edit::Array::len),
            };
            let before = count(nodes);
            if let Some(tables) = nodes.as_array_of_tables_mut() {
                tables.retain(|table| !is_node(table, name));
            } else if let Some(array) = nodes.as_array_mut() {
                array.retain(|entry| !entry.as_inline_table().is_some_and(|table| is_node(table, name)));
            }
            Ok(count(nodes) < before)
        })
    }

    pub fn effective_wake_lock_mode(&self, is_laptop: bool) -> WakeLockMode {
        self.wake_lock.unwrap_or({
            // The current backend uses Linux systemd-logind.
            if !cfg!(target_os = "linux") {
                WakeLockMode::Off
            } else if is_laptop {
                WakeLockMode::OnInference
            } else {
                WakeLockMode::Always
            }
        })
    }

    /// Returns static `remote_nodes` merged with read-only dynamic nodes from
    /// `storage.dynamic_nodes_path` (`nodes.json`). Static entries take precedence on
    /// case-insensitive name collisions; each tuple reports `(node, is_dynamic)`.
    pub fn effective_remote_nodes_with_source(&self) -> Vec<(RemoteNode, bool)> {
        let mut out: Vec<(RemoteNode, bool)> = self
            .remote_nodes
            .iter()
            .filter(|n| !n.name.trim().is_empty() && !n.url.trim().is_empty())
            .cloned()
            .map(|n| (n, false))
            .collect();
        for dyn_node in load_dynamic_nodes(&self.storage.dynamic_nodes_path) {
            let exists = out
                .iter()
                .any(|(existing, _)| existing.name.eq_ignore_ascii_case(&dyn_node.name));
            if !exists {
                out.push((dyn_node, true));
            }
        }
        out
    }

    pub fn effective_remote_nodes(&self) -> Vec<RemoteNode> {
        self.effective_remote_nodes_with_source()
            .into_iter()
            .map(|(n, _)| n)
            .collect()
    }

    /// Resolves an arbitrary API key environment variable by checking the process
    /// environment first, then `secrets_env_path`, then any `extra_env_paths`.
    /// Never logs or persists the resolved secret.
    pub fn resolve_env_secret(&self, env_key: &str) -> Option<SecretString> {
        self.resolve_env_secret_with(env_key, |key| std::env::var(key).ok())
    }

    pub fn resolve_env_secret_with<F>(&self, env_key: &str, get_env: F) -> Option<SecretString>
    where
        F: Fn(&str) -> Option<String>,
    {
        let key = env_key.trim();
        if key.is_empty() {
            return None;
        }
        if let Some(val) = first_nonempty_env(&get_env, key, None) {
            return Some(SecretString::new(val));
        }
        if let Some(val) = parse_env_file_value(&self.secrets_env_path, key) {
            return Some(SecretString::new(val));
        }
        for path in &self.extra_env_paths {
            if let Some(val) = parse_env_file_value(path, key) {
                return Some(SecretString::new(val));
            }
        }
        None
    }

    /// Reports which source holds `env_key` (`"env"`, `"secrets.env"`, or `"extra_env"`)
    /// without ever exposing its value.
    pub fn resolve_env_secret_source(&self, env_key: &str) -> Option<&'static str> {
        let key = env_key.trim();
        if key.is_empty() {
            return None;
        }
        if std::env::var(key).ok().is_some_and(|v| !v.trim().is_empty()) {
            return Some("env");
        }
        if parse_env_file_value(&self.secrets_env_path, key).is_some() {
            return Some("secrets.env");
        }
        for path in &self.extra_env_paths {
            if parse_env_file_value(path, key).is_some() {
                return Some("extra_env");
            }
        }
        None
    }

    pub fn resolve_unsloth_api_key(&self) -> Option<SecretString> {
        self.resolve_env_secret("UNSLOTH_STUDIO_API_KEY")
    }

    pub fn resolve_unsloth_api_key_with<F>(&self, get_env: F) -> Option<SecretString>
    where
        F: Fn(&str) -> Option<String>,
    {
        self.resolve_env_secret_with("UNSLOTH_STUDIO_API_KEY", get_env)
    }
}

fn parse_env_file_value(path: &Path, key: &str) -> Option<String> {
    let raw = fs::read_to_string(path).ok()?;
    let prefix = format!("{key}=");
    for raw_line in raw.lines() {
        let mut line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if let Some(stripped) = line.strip_prefix("export ") {
            line = stripped.trim();
        }
        if let Some(val_raw) = line.strip_prefix(&prefix) {
            let mut val = val_raw.trim();
            if val.len() >= 2
                && ((val.starts_with('"') && val.ends_with('"'))
                    || (val.starts_with('\'') && val.ends_with('\'')))
            {
                val = &val[1..val.len() - 1];
            }
            let val = val.trim();
            if !val.is_empty() {
                return Some(val.to_string());
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use super::*;

    #[test]
    fn secret_string_redacts_debug_and_display() {
        let secret = SecretString::new("sk-super-secret-value-1234");
        assert_eq!(format!("{secret}"), "[REDACTED]");
        assert_eq!(format!("{secret:?}"), "SecretString([REDACTED])");
        assert!(!format!("{secret:?}").contains("sk-super-secret"));
        assert_eq!(secret.expose(), "sk-super-secret-value-1234");
    }

    #[test]
    fn toml_round_trip_and_partial_deserialize() {
        let dir = tempfile::tempdir().unwrap();
        let cfg_path = dir.path().join("nested").join("config.toml");

        let mut cfg = AppConfig {
            port: 11440,
            models_dir: Some(PathBuf::from("/mnt/models")),
            wake_lock: Some(WakeLockMode::Always),
            ..Default::default()
        };
        cfg.remote_nodes.push(RemoteNode {
            name: "GPU Box".to_string(),
            url: "http://100.64.0.10:11435/".to_string(),
            ephemeral: false,
            api_key_env: None,
            protocol: RemoteProtocol::OpenAi,
        });
        cfg.normalize();
        cfg.save(&cfg_path).unwrap();

        let loaded = AppConfig::load_or_default(Some(&cfg_path)).unwrap();
        assert_eq!(loaded.port, 11440);
        assert_eq!(loaded.models_dir, Some(PathBuf::from("/mnt/models")));
        assert_eq!(loaded.wake_lock, Some(WakeLockMode::Always));
        assert_eq!(loaded.remote_nodes[0].url, "http://100.64.0.10:11435");

        let partial_path = dir.path().join("partial.toml");
        fs::write(&partial_path, "port = 12345\n").unwrap();
        let partial: AppConfig = toml::from_str(&fs::read_to_string(partial_path).unwrap()).unwrap();
        assert_eq!(partial.port, 12345);
        assert_eq!(partial.host, "127.0.0.1");
        assert_eq!(partial.backends.ollama_url, "http://127.0.0.1:11434");
        assert_eq!(partial.backends.llama_server_url, "http://127.0.0.1:8080");
    }

    #[test]
    fn saving_agent_control_changes_nothing_else() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("murmur/config.toml");
        let read = || fs::read_to_string(&path).unwrap();
        AppConfig::save_agent_control(&path, true).unwrap();
        assert_eq!(read(), "agent_control = true\n");

        let mine = "# mine\nport = 12345\nagent_control = false # why\nown = 1\n\n[ui]\nsetup_completed = true\n";
        fs::write(&path, mine).unwrap();
        AppConfig::save_agent_control(&path, true).unwrap();
        assert_eq!(read(), mine.replace("= false", "= true"));

        // Without the setting it goes above the first section, where it still counts.
        fs::write(&path, "[ui]\nsetup_completed = true\n").unwrap();
        AppConfig::save_agent_control(&path, true).unwrap();
        let saved: AppConfig = toml::from_str(&read()).unwrap();
        assert!(saved.agent_control && saved.ui.setup_completed);

        fs::write(&path, "port = = 1").unwrap();
        assert!(AppConfig::save_agent_control(&path, true).is_err());
        assert_eq!(read(), "port = = 1");
    }

    #[test]
    fn saving_or_removing_a_node_changes_only_its_entry() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("murmur/config.toml");
        let read = || fs::read_to_string(&path).unwrap();
        let nodes = || toml::from_str::<AppConfig>(&read()).unwrap().remote_nodes;
        let node = |name: &str, port: u16, key: Option<&str>| RemoteNode {
            name: name.into(),
            url: format!("http://192.168.1.20:{port}"),
            ephemeral: false,
            api_key_env: key.map(Into::into),
            protocol: RemoteProtocol::OpenAi,
        };

        // Nothing to remove, so no file appears.
        assert!(!AppConfig::delete_remote_node(&path, "laptop").unwrap());
        assert!(!path.exists());
        AppConfig::save_remote_node(&path, &node("laptop", 1, None)).unwrap();
        assert_eq!(nodes(), [node("laptop", 1, None)]);

        let mine = "# mine\nport = 12345 # why\nown = 1\n\n[[remote_nodes]]\nname = \"desk\"\n\
                    url = \"http://192.168.1.20:1\" # upstairs\napi_key_env = \"DESK\"\nnote = 1\n\n\
                    # the old one\n[[remote_nodes]]\nname = \"laptop\"\nurl = \"http://192.168.1.20:2\"\n\n\
                    # looks\n[ui]\nsetup_completed = true\n";
        fs::write(&path, mine).unwrap();
        assert!(!AppConfig::delete_remote_node(&path, "nobody").unwrap());
        assert_eq!(read(), mine);
        assert!(AppConfig::delete_remote_node(&path, "LAPTOP").unwrap());
        let (before, rest) = mine.split_once("# the old one").unwrap();
        let after = rest.split_once("\n\n").unwrap().1;
        assert_eq!(read(), format!("{before}{after}"));

        AppConfig::save_remote_node(&path, &node("Desk", 3, None)).unwrap();
        assert_eq!(nodes(), [node("Desk", 3, None)]);
        for kept in ["# mine", "# why", "own = 1", ":3\" # upstairs", "note = 1", "# looks\n[ui]"] {
            assert!(read().contains(kept), "{kept} in\n{}", read());
        }
        AppConfig::save_remote_node(&path, &node("laptop", 4, Some("KEY"))).unwrap();
        assert_eq!(nodes(), [node("Desk", 3, None), node("laptop", 4, Some("KEY"))]);
        assert!(toml::from_str::<AppConfig>(&read()).unwrap().ui.setup_completed);

        // Lists can also be written on one line, and Murmur itself writes an empty one that way.
        for list in ["[]", "[{ name = \"desk\", url = \"http://192.168.1.20:1\" }]"] {
            fs::write(&path, format!("remote_nodes = {list}\nport = 12345\n\n[ui]\nsetup_completed = true\n")).unwrap();
            AppConfig::save_remote_node(&path, &node("laptop", 4, None)).unwrap();
            AppConfig::save_remote_node(&path, &node("laptop", 5, None)).unwrap();
            assert_eq!(nodes().last(), Some(&node("laptop", 5, None)));
            assert!(AppConfig::delete_remote_node(&path, "laptop").unwrap());
            assert_eq!(nodes().len(), usize::from(list != "[]"));
            let kept: AppConfig = toml::from_str(&read()).unwrap();
            assert!(kept.port == 12345 && kept.ui.setup_completed);
        }

        for broken in ["port = = 1", "port = \"no\"\n[[remote_nodes]]\nname = \"desk\"\nurl = \"http://a\"\n"] {
            fs::write(&path, broken).unwrap();
            assert!(AppConfig::save_remote_node(&path, &node("laptop", 4, None)).is_err());
            assert!(AppConfig::delete_remote_node(&path, "desk").is_err());
            assert_eq!(read(), broken);
        }
    }

    #[test]
    fn apply_env_overrides_and_fallbacks() {
        let mut cfg = AppConfig::default();
        let env: HashMap<&str, &str> = HashMap::from([
            ("MURMUR_HOST", "127.0.0.1"),
            ("MURMUR_PORT", "11500"),
            ("UNSLOTH_URL", "http://127.0.0.1:9999/"),
            ("LLAMA_SERVER_URL", "http://127.0.0.1:8088/"),
            ("STRATA_URL", "http://127.0.0.1:11499/"),
            ("OLLAMA_URL", "http://127.0.0.1:11439/"),
            ("MODELS_DIR", "/data/models"),
            ("MURMUR_WAKE_LOCK", "on-inference"),
        ]);
        cfg.apply_env_with(|k| env.get(k).map(|v| (*v).to_string()))
            .unwrap();

        assert_eq!(cfg.host, "127.0.0.1");
        assert_eq!(cfg.port, 11500);
        assert_eq!(cfg.backends.unsloth_url, "http://127.0.0.1:9999");
        assert_eq!(cfg.backends.llama_server_url, "http://127.0.0.1:8088");
        assert_eq!(cfg.backends.strata_url, "http://127.0.0.1:11499");
        assert_eq!(cfg.backends.ollama_url, "http://127.0.0.1:11439");
        assert_eq!(cfg.models_dir, Some(PathBuf::from("/data/models")));
        assert_eq!(cfg.wake_lock, Some(WakeLockMode::OnInference));
    }

    #[test]
    fn apply_env_rejects_invalid_port_and_wake_lock() {
        let mut cfg = AppConfig::default();
        let err = cfg
            .apply_env_with(|k| (k == "MURMUR_PORT").then(|| "0".to_string()))
            .unwrap_err();
        assert!(err.to_string().contains("port"));

        let err = cfg
            .apply_env_with(|k| (k == "MURMUR_WAKE_LOCK").then(|| "maybe".to_string()))
            .unwrap_err();
        assert!(err.to_string().contains("wake_lock"));
    }

    #[test]
    fn resolve_unsloth_api_key_prefers_env_then_dotenv() {
        let dir = tempfile::tempdir().unwrap();
        let env_file = dir.path().join(".env");
        fs::write(
            &env_file,
            "# comment\n\nOTHER=foo\nexport UNSLOTH_STUDIO_API_KEY=\"from-dotenv-secret\"\n",
        )
        .unwrap();

        let cfg = AppConfig {
            secrets_env_path: env_file,
            ..Default::default()
        };

        let from_file = cfg.resolve_unsloth_api_key_with(|_| None).unwrap();
        assert_eq!(from_file.expose(), "from-dotenv-secret");
        assert_eq!(format!("{from_file}"), "[REDACTED]");

        let from_env = cfg
            .resolve_unsloth_api_key_with(|k| {
                (k == "UNSLOTH_STUDIO_API_KEY").then(|| "from-env-secret".to_string())
            })
            .unwrap();
        assert_eq!(from_env.expose(), "from-env-secret");
    }

    #[test]
    fn wake_lock_defaults_depend_on_platform_and_laptop_flag() {
        let mut cfg = AppConfig::default();
        if cfg!(target_os = "linux") {
            assert_eq!(cfg.effective_wake_lock_mode(true), WakeLockMode::OnInference);
            assert_eq!(cfg.effective_wake_lock_mode(false), WakeLockMode::Always);
        } else {
            assert_eq!(cfg.effective_wake_lock_mode(true), WakeLockMode::Off);
            assert_eq!(cfg.effective_wake_lock_mode(false), WakeLockMode::Off);
        }

        cfg.wake_lock = Some(WakeLockMode::Always);
        assert_eq!(cfg.effective_wake_lock_mode(true), WakeLockMode::Always);

        cfg.wake_lock = Some(WakeLockMode::Off);
        assert_eq!(cfg.effective_wake_lock_mode(true), WakeLockMode::Off);
        assert_eq!(cfg.effective_wake_lock_mode(false), WakeLockMode::Off);
    }

    #[test]
    fn otlp_config_defaults_toml_and_env_overrides() {
        let mut cfg = AppConfig::default();
        assert_eq!(cfg.otlp_traces_endpoint, None);
        assert_eq!(cfg.otlp_project_name, "murmur");

        let parsed: AppConfig = toml::from_str(
            "otlp_traces_endpoint = \" http://127.0.0.1:6006/v1/traces/ \"\notlp_project_name = \"   \"\n",
        )
        .unwrap();
        let mut parsed = parsed;
        parsed.normalize();
        assert_eq!(
            parsed.otlp_traces_endpoint.as_deref(),
            Some("http://127.0.0.1:6006/v1/traces")
        );
        assert_eq!(parsed.otlp_project_name, "murmur");

        let env: HashMap<&str, &str> = HashMap::from([
            ("MURMUR_OTLP_ENDPOINT", "http://127.0.0.1:6006/v1/traces/"),
            ("MURMUR_OTLP_PROJECT", "nyx-workers"),
        ]);
        cfg.apply_env_with(|k| env.get(k).map(|v| (*v).to_string()))
            .unwrap();
        assert_eq!(
            cfg.otlp_traces_endpoint.as_deref(),
            Some("http://127.0.0.1:6006/v1/traces")
        );
        assert_eq!(cfg.otlp_project_name, "nyx-workers");

        cfg.otlp_traces_endpoint = Some("   ".to_string());
        cfg.normalize();
        assert_eq!(cfg.otlp_traces_endpoint, None);
    }

    #[test]
    fn remote_node_deserialization_is_backwards_compatible_and_normalizes_v1_base() {
        let legacy_toml = r#"
[[remote_nodes]]
name = "NYX"
url = "http://100.64.0.10:11435/"

[[remote_nodes]]
name = "tunnel-gpu"
url = "http://127.0.0.1:8000/v1/"
ephemeral = true
api_key_env = "REMOTE_GPU_KEY"
"#;
        let mut cfg: AppConfig = toml::from_str(legacy_toml).unwrap();
        cfg.normalize();

        assert_eq!(cfg.remote_nodes.len(), 2);
        assert_eq!(cfg.remote_nodes[0].name, "NYX");
        assert!(!cfg.remote_nodes[0].ephemeral);
        assert_eq!(cfg.remote_nodes[0].api_key_env, None);
        assert_eq!(cfg.remote_nodes[0].api_base_url(), "http://100.64.0.10:11435");

        assert_eq!(cfg.remote_nodes[1].name, "tunnel-gpu");
        assert!(cfg.remote_nodes[1].ephemeral);
        assert_eq!(
            cfg.remote_nodes[1].api_key_env.as_deref(),
            Some("REMOTE_GPU_KEY")
        );
        assert_eq!(cfg.remote_nodes[1].api_base_url(), "http://127.0.0.1:8000");
    }

    #[test]
    fn dynamic_nodes_json_merges_deduplicates_and_handles_missing_file() {
        let dir = tempfile::tempdir().unwrap();
        let missing_path = dir.path().join("does_not_exist.json");
        assert!(load_dynamic_nodes(&missing_path).is_empty());

        let nodes_path = dir.path().join("nodes.json");
        fs::write(
            &nodes_path,
            r#"[
  {"name": "tunnel", "url": "http://127.0.0.1:8000/v1", "kind": "ephemeral", "api_key_env": ""},
  {"name": "cloud-pod", "url": "https://pod.example/v1/", "kind": "ephemeral", "api_key_env": "POD_TOKEN"},
  {"name": "static-box", "url": "http://10.0.0.9:11435", "kind": "persistent", "api_key_env": null}
]"#,
        )
        .unwrap();

        let mut cfg = AppConfig {
            storage: StorageConfig {
                dynamic_nodes_path: nodes_path,
                ..Default::default()
            },
            remote_nodes: vec![RemoteNode {
                name: "STATIC-BOX".to_string(),
                url: "http://10.0.0.2:11435".to_string(),
                ephemeral: false,
                api_key_env: None,
                protocol: RemoteProtocol::OpenAi,
            }],
            ..Default::default()
        };
        cfg.normalize();

        let merged = cfg.effective_remote_nodes_with_source();
        assert_eq!(merged.len(), 3);
        // Static config wins on case-insensitive name match.
        assert_eq!(merged[0].0.name, "STATIC-BOX");
        assert_eq!(merged[0].0.url, "http://10.0.0.2:11435");
        assert!(!merged[0].1);

        assert_eq!(merged[1].0.name, "tunnel");
        assert!(merged[1].0.ephemeral);
        assert_eq!(merged[1].0.api_key_env, None);
        assert_eq!(merged[1].0.api_base_url(), "http://127.0.0.1:8000");
        assert!(merged[1].1);

        assert_eq!(merged[2].0.name, "cloud-pod");
        assert!(merged[2].0.ephemeral);
        assert_eq!(merged[2].0.api_key_env.as_deref(), Some("POD_TOKEN"));
        assert!(merged[2].1);
    }

    #[test]
    fn resolve_env_secret_reads_arbitrary_key_without_leaking() {
        let dir = tempfile::tempdir().unwrap();
        let env_file = dir.path().join(".env");
        fs::write(&env_file, "CUSTOM_REMOTE_TOKEN='super-secret-value'\n").unwrap();
        let cfg = AppConfig {
            secrets_env_path: env_file,
            ..Default::default()
        };
        let from_file = cfg
            .resolve_env_secret_with("CUSTOM_REMOTE_TOKEN", |_| None)
            .expect("secret from dotenv");
        assert_eq!(from_file.expose(), "super-secret-value");
        assert_eq!(format!("{from_file}"), "[REDACTED]");
        assert!(!format!("{from_file:?}").contains("super-secret-value"));

        let from_env = cfg
            .resolve_env_secret_with("CUSTOM_REMOTE_TOKEN", |k| {
                (k == "CUSTOM_REMOTE_TOKEN").then(|| "env-wins".to_string())
            })
            .expect("secret from env");
        assert_eq!(from_env.expose(), "env-wins");
    }
}
