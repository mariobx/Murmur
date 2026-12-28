#![forbid(unsafe_code)]

use std::fs;
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::config::RemoteProtocol;
use crate::error::{CoreError, CoreResult};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LocalEnginePreset {
    pub id: String,
    pub label: String,
    pub default_url: String,
    pub install_url: String,
    pub category: String,
    pub description: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LocalEngineStatus {
    pub id: String,
    pub label: String,
    pub url: String,
    pub install_url: String,
    pub category: String,
    pub description: String,
    pub online: bool,
    #[serde(default)]
    pub latency_ms: f64,
    #[serde(default)]
    pub models: Vec<String>,
}

pub fn default_local_engine_presets() -> Vec<LocalEnginePreset> {
    vec![
        LocalEnginePreset {
            id: "ollama".to_string(),
            label: "Ollama".to_string(),
            default_url: "http://127.0.0.1:11434".to_string(),
            install_url: "https://ollama.com/download".to_string(),
            category: "Desktop".to_string(),
            description: "One-click local LLM runner for macOS, Linux, and Windows".to_string(),
        },
        LocalEnginePreset {
            id: "lmstudio".to_string(),
            label: "LM Studio".to_string(),
            default_url: "http://127.0.0.1:1234".to_string(),
            install_url: "https://lmstudio.ai".to_string(),
            category: "Desktop".to_string(),
            description: "Desktop local model manager with OpenAI-compatible server".to_string(),
        },
        LocalEnginePreset {
            id: "llama-server".to_string(),
            label: "llama.cpp Server".to_string(),
            default_url: "http://127.0.0.1:8080".to_string(),
            install_url: "https://github.com/ggml-org/llama.cpp".to_string(),
            category: "Local Runtime".to_string(),
            description: "High-performance GGUF server with router mode".to_string(),
        },
        LocalEnginePreset {
            id: "vllm".to_string(),
            label: "vLLM".to_string(),
            default_url: "http://127.0.0.1:8000".to_string(),
            install_url: "https://docs.vllm.ai/en/latest/getting_started/installation.html".to_string(),
            category: "High-Throughput".to_string(),
            description: "PagedAttention high-throughput OpenAI-compatible GPU server".to_string(),
        },
        LocalEnginePreset {
            id: "sglang".to_string(),
            label: "SGLang".to_string(),
            default_url: "http://127.0.0.1:30000".to_string(),
            install_url: "https://docs.sglang.ai/start/install.html".to_string(),
            category: "High-Throughput".to_string(),
            description: "RadixAttention fast serving runtime for LLMs and VLMs".to_string(),
        },
        LocalEnginePreset {
            id: "mlx".to_string(),
            label: "MLX LM Server".to_string(),
            default_url: "http://127.0.0.1:8081".to_string(),
            install_url: "https://github.com/ml-explore/mlx-lm".to_string(),
            category: "Apple Silicon".to_string(),
            description: "Native Apple Silicon MLX OpenAI-compatible server".to_string(),
        },
        LocalEnginePreset {
            id: "unsloth".to_string(),
            label: "Unsloth Studio".to_string(),
            default_url: "http://127.0.0.1:8888".to_string(),
            install_url: "https://docs.unsloth.ai".to_string(),
            category: "Local Runtime".to_string(),
            description: "Unsloth local serving and fine-tuning engine".to_string(),
        },
        LocalEnginePreset {
            id: "strata".to_string(),
            label: "Strata Engine".to_string(),
            default_url: "http://127.0.0.1:11436".to_string(),
            install_url: "https://github.com/strata-ai/strata".to_string(),
            category: "Local Runtime".to_string(),
            description: "Packed-weight local inference server".to_string(),
        },
    ]
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SecretSaveRequest {
    pub env_key: String,
    pub value: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SecretActionResponse {
    pub ok: bool,
    pub env_key: String,
    pub stored: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SecretsListResponse {
    pub path: String,
    pub keys: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ProviderTestRequest {
    pub url: String,
    #[serde(default)]
    pub protocol: RemoteProtocol,
    #[serde(default)]
    pub api_key_env: Option<String>,
    #[serde(default)]
    pub api_key_override: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ProviderTestResponse {
    pub ok: bool,
    pub latency_ms: f64,
    pub models_count: usize,
    #[serde(default)]
    pub sample_models: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AutoConfigureRequest {
    pub target: String,
    #[serde(default)]
    pub dry_run: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AutoConfigureFilePreview {
    pub path: String,
    pub existed: bool,
    pub backup_path: Option<String>,
    pub preview_json: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AutoConfigureResponse {
    pub ok: bool,
    pub target: String,
    pub applied: bool,
    pub files: Vec<AutoConfigureFilePreview>,
    pub message: String,
}

pub const GCLOUD_ADC_ENV_MARKER: &str = "GCLOUD_ADC";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ColabModelPreset {
    pub id: String,
    pub label: String,
    pub min_vram_gb: u32,
    pub preferred_engine: String,
    pub served_name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hf_repo: Option<String>,
    pub notes: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GoogleCloudStatusResponse {
    pub gcloud_installed: bool,
    pub authenticated: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_id: Option<String>,
    pub region: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vertex_openai_url: Option<String>,
    pub colab_notebook_url: String,
    pub colab_local_online: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub colab_connected_url: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub colab_models: Vec<String>,
    #[serde(default)]
    pub colab_cli_installed: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub colab_cli_sessions: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub colab_presets: Vec<ColabModelPreset>,
    pub ai_studio_key_set: bool,
    pub ai_studio_key_url: String,
    pub gcloud_install_url: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ColabLaunchRequest {
    /// Target GPU accelerator: `"auto"`, `"T4"`, `"L4"`, `"G4"`, `"A100"`, or `"H100"`.
    #[serde(default = "default_colab_auto")]
    pub gpu: String,
    /// Preset ID (e.g. `"auto"`, `"qwen4-agentic387"`, `"gemma4-26b"`) or HuggingFace `repo[::subfolder]`.
    #[serde(default = "default_colab_auto")]
    pub model: String,
    /// Inference engine: `"auto"`, `"llama.cpp"`, `"vllm"`, or `"ollama"`.
    #[serde(default = "default_colab_auto")]
    pub engine: String,
    /// Transport: `"ssh"` (native `colab ssh --proxy-mode`, zero Cloudflare throttling), `"cloudflared"`, or `"tailscale"`.
    #[serde(default = "default_colab_tunnel")]
    pub tunnel: String,
    /// Optional Colab CLI session name (defaults to `"murmur-gpu"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session: Option<String>,
    /// Optional Murmur remote node name (defaults to `"colab"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub node_name: Option<String>,
    /// Request high-RAM Colab shape when supported (Pro/Pro+).
    #[serde(default)]
    pub high_mem: bool,
}

fn default_colab_auto() -> String {
    "auto".to_string()
}

fn default_colab_tunnel() -> String {
    "ssh".to_string()
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ColabLaunchResponse {
    pub ok: bool,
    pub started: bool,
    pub session: String,
    pub gpu: String,
    pub model: String,
    pub engine: String,
    pub tunnel: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub log_path: Option<String>,
    pub message: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ColabStopRequest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ColabStopResponse {
    pub ok: bool,
    pub session: String,
    pub message: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ColabPresetsResponse {
    pub colab_cli_installed: bool,
    pub install_cmd: String,
    pub auth_cmd: String,
    pub presets: Vec<ColabModelPreset>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ColabConnectRequest {
    /// Accepts a `murmur-colab://https://.../v1#KEY` link, a plain tunnel/localhost URL,
    /// or raw copy-pasted Colab notebook cell output containing both an API key and URL.
    pub input: String,
    /// Optional target remote node name (defaults to `"colab"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub node_name: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ColabConnectResponse {
    pub ok: bool,
    pub node: String,
    pub url: String,
    pub key_saved: bool,
    pub online: bool,
    #[serde(default)]
    pub models: Vec<String>,
    pub latency_ms: f64,
    pub message: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GoogleLoginResponse {
    pub ok: bool,
    pub started: bool,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub install_url: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OnboardingStatusResponse {
    pub setup_completed: bool,
    pub should_show_wizard: bool,
    pub online_local_engines: usize,
    pub configured_providers: usize,
    pub detected_orchestrators: Vec<String>,
    pub gateway_base_url: String,
    pub mcp_url: String,
}

pub fn validate_env_key(key: &str) -> CoreResult<String> {
    let trimmed = key.trim();
    if !(2..=64).contains(&trimmed.len()) {
        return Err(CoreError::InvalidConfig(format!(
            "env key length must be 2..=64, got {}",
            trimmed.len()
        )));
    }
    let first = trimmed.as_bytes()[0];
    if !first.is_ascii_uppercase() {
        return Err(CoreError::InvalidConfig(format!(
            "env key must start with an uppercase ASCII letter, got '{}'",
            trimmed
        )));
    }
    for c in trimmed.chars() {
        if !((c.is_ascii_uppercase()) || c.is_ascii_digit() || c == '_') {
            return Err(CoreError::InvalidConfig(format!(
                "env key contains invalid character '{}'",
                c
            )));
        }
    }
    Ok(trimmed.to_string())
}

fn escape_env_value(value: &str) -> String {
    value.replace('\\', "\\\\").replace('"', "\\\"")
}

fn write_atomic(path: &Path, content: &str) -> CoreResult<()> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent)?;
    }
    let tmp = path.with_extension("env.tmp");
    fs::write(&tmp, content)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let perms = fs::metadata(&tmp)?.permissions();
        let mut perms = perms;
        perms.set_mode(0o600);
        fs::set_permissions(&tmp, perms)?;
    }
    fs::rename(&tmp, path)?;
    Ok(())
}

pub fn save_secret_env_var(path: &Path, key: &str, value: &str) -> CoreResult<()> {
    let key = validate_env_key(key)?;
    let value = value.trim();
    if value.is_empty() {
        return Err(CoreError::InvalidConfig("secret value must not be empty".to_string()));
    }
    if value.contains('\n') || value.contains('\r') {
        return Err(CoreError::InvalidConfig(
            "secret value must not contain newlines".to_string(),
        ));
    }

    let mut lines: Vec<String> = if path.exists() {
        let raw = fs::read_to_string(path)?;
        raw.lines().map(|l| l.to_string()).collect()
    } else {
        Vec::new()
    };

    let escaped = escape_env_value(value);
    let new_line = format!("{key}=\"{escaped}\"");

    let mut found = false;
    for line in lines.iter_mut() {
        let trimmed = line.trim();
        let stripped = trimmed.strip_prefix("export ").unwrap_or(trimmed);
        if let Some(rest) = stripped.strip_prefix(&format!("{key}=")) {
            let _ = rest;
            *line = new_line.clone();
            found = true;
            break;
        }
    }
    if !found {
        lines.push(new_line);
    }

    let content = lines.join("\n") + "\n";
    write_atomic(path, &content)
}

pub fn delete_secret_env_var(path: &Path, key: &str) -> CoreResult<bool> {
    let key = validate_env_key(key)?;
    if !path.exists() {
        return Ok(false);
    }
    let raw = fs::read_to_string(path)?;
    let lines: Vec<String> = raw.lines().map(|l| l.to_string()).collect();
    let mut removed = false;
    let mut out: Vec<String> = Vec::with_capacity(lines.len());
    for line in lines {
        let trimmed = line.trim();
        let stripped = trimmed.strip_prefix("export ").unwrap_or(trimmed);
        if stripped.starts_with(&format!("{key}=")) {
            removed = true;
            continue;
        }
        out.push(line);
    }
    if removed {
        let content = out.join("\n") + "\n";
        write_atomic(path, &content)?;
        Ok(true)
    } else {
        Ok(false)
    }
}

pub fn list_secret_env_keys(path: &Path) -> Vec<String> {
    let Ok(raw) = fs::read_to_string(path) else {
        return Vec::new();
    };
    let mut keys: Vec<String> = Vec::new();
    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let stripped = trimmed.strip_prefix("export ").unwrap_or(trimmed);
        let Some(eq_pos) = stripped.find('=') else {
            continue;
        };
        let key_part = stripped[..eq_pos].trim();
        let val_part = stripped[eq_pos + 1..].trim();
        if key_part.is_empty() || val_part.is_empty() {
            continue;
        }
        keys.push(key_part.to_string());
    }
    keys.sort();
    keys.dedup();
    keys
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_engine_presets_cover_all_eight_engines_with_https_install_links() {
        let presets = default_local_engine_presets();
        assert_eq!(presets.len(), 8);
        let expected_ids = [
            "ollama",
            "lmstudio",
            "llama-server",
            "vllm",
            "sglang",
            "mlx",
            "unsloth",
            "strata",
        ];
        for (i, p) in presets.iter().enumerate() {
            assert_eq!(p.id, expected_ids[i]);
            assert!(p.install_url.starts_with("https://"), "install_url must be https");
            assert!(!p.install_url.is_empty());
            assert!(!p.default_url.is_empty());
            assert!(!p.label.is_empty());
            assert!(!p.category.is_empty());
            assert!(!p.description.is_empty());
        }
    }

    #[test]
    fn validate_env_key_accepts_valid_and_rejects_injection() {
        assert_eq!(validate_env_key("API_KEY").unwrap(), "API_KEY");
        assert_eq!(validate_env_key("  MY_KEY_123  ").unwrap(), "MY_KEY_123");
        assert_eq!(validate_env_key("A_B").unwrap(), "A_B");
        assert!(validate_env_key("a").is_err());
        assert!(validate_env_key("A").is_err());
        assert!(validate_env_key("A B").is_err());
        assert!(validate_env_key("A$B").is_err());
        assert!(validate_env_key("A=B").is_err());
        assert!(validate_env_key("aB").is_err());
        assert!(validate_env_key("").is_err());
        assert!(validate_env_key(&"A".repeat(65)).is_err());
        assert!(validate_env_key(&"A".repeat(64)).is_ok());
    }

    #[test]
    fn save_list_update_and_delete_secret_env_var_sets_0600_and_never_corrupts_siblings() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("secrets.env");

        // Initial save
        save_secret_env_var(&path, "API_KEY", "secret-value-1").unwrap();
        save_secret_env_var(&path, "OTHER_KEY", "other-value").unwrap();

        // Verify file exists and has correct permissions on Unix
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let meta = fs::metadata(&path).unwrap();
            let mode = meta.permissions().mode() & 0o777;
            assert_eq!(mode, 0o600, "file must be 0600");
        }

        // Verify content
        let content = fs::read_to_string(&path).unwrap();
        assert!(content.contains("API_KEY=\"secret-value-1\""));
        assert!(content.contains("OTHER_KEY=\"other-value\""));

        // List keys
        let keys = list_secret_env_keys(&path);
        assert_eq!(keys, vec!["API_KEY".to_string(), "OTHER_KEY".to_string()]);

        // Update one key, verify sibling intact
        save_secret_env_var(&path, "API_KEY", "updated-value").unwrap();
        let content = fs::read_to_string(&path).unwrap();
        assert!(content.contains("API_KEY=\"updated-value\""));
        assert!(content.contains("OTHER_KEY=\"other-value\""));

        // Verify escaping of special characters
        save_secret_env_var(&path, "ESCAPED_KEY", "has \"quotes\" and \\backslash").unwrap();
        let content = fs::read_to_string(&path).unwrap();
        assert!(content.contains(r#"ESCAPED_KEY="has \"quotes\" and \\backslash""#));

        // Delete one key, verify sibling intact
        let removed = delete_secret_env_var(&path, "API_KEY").unwrap();
        assert!(removed);
        let content = fs::read_to_string(&path).unwrap();
        assert!(!content.contains("API_KEY="));
        assert!(content.contains("OTHER_KEY=\"other-value\""));
        assert!(content.contains("ESCAPED_KEY="));

        // Delete non-existent key
        let removed = delete_secret_env_var(&path, "NONEXISTENT").unwrap();
        assert!(!removed);

        // Delete from non-existent file
        let missing = dir.path().join("missing.env");
        let removed = delete_secret_env_var(&missing, "API_KEY").unwrap();
        assert!(!removed);

        // List keys from missing file
        let keys = list_secret_env_keys(&missing);
        assert!(keys.is_empty());

        // Verify comments and empty lines are preserved
        let path2 = dir.path().join("with_comments.env");
        fs::write(
            &path2,
            "# This is a comment\n\nAPI_KEY=\"val1\"\n# another comment\nOTHER_KEY=\"val2\"\n",
        )
        .unwrap();
        save_secret_env_var(&path2, "API_KEY", "val1-updated").unwrap();
        let content = fs::read_to_string(&path2).unwrap();
        assert!(content.contains("# This is a comment"));
        assert!(content.contains("# another comment"));
        assert!(content.contains("API_KEY=\"val1-updated\""));
        assert!(content.contains("OTHER_KEY=\"val2\""));
    }
}
