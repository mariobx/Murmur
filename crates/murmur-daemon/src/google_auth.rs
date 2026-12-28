#![forbid(unsafe_code)]

use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use murmur_core::{
    AppConfig, ColabLaunchRequest, ColabLaunchResponse, ColabModelPreset, ColabStopResponse,
    GCLOUD_ADC_ENV_MARKER, GoogleCloudStatusResponse, GoogleLoginResponse, SecretString,
};

pub const COLAB_API_KEY_ENV: &str = "COLAB_VLLM_API_KEY";
pub const COLAB_CLI_INSTALL_CMD: &str = "uv tool install google-colab-cli";
pub const COLAB_OAUTH_SCOPES: &str = "openid,https://www.googleapis.com/auth/cloud-platform,https://www.googleapis.com/auth/userinfo.email,https://www.googleapis.com/auth/colaboratory";
pub const DEFAULT_COLAB_SESSION: &str = "murmur-gpu";
const EMBEDDED_COLAB_LAUNCHER: &str = include_str!("../../../contrib/colab_launch.py");

const GCLOUD_INSTALL_URL: &str = "https://cloud.google.com/sdk/docs/install";
const COLAB_NOTEBOOK_URL: &str =
    "https://colab.research.google.com/github/mariobx/Murmur/blob/main/contrib/colab-serve.ipynb";
const AI_STUDIO_KEY_URL: &str = "https://aistudio.google.com/apikey";
const DEFAULT_VERTEX_REGION: &str = "us-central1";
const ADC_TOKEN_TTL: Duration = Duration::from_secs(45 * 60);

struct CachedAdcToken {
    token: SecretString,
    fetched_at: Instant,
}

static ADC_TOKEN_CACHE: OnceLock<Mutex<Option<CachedAdcToken>>> = OnceLock::new();

fn cache_lock() -> &'static Mutex<Option<CachedAdcToken>> {
    ADC_TOKEN_CACHE.get_or_init(|| Mutex::new(None))
}

fn run_gcloud_capture(args: &[&str]) -> Option<String> {
    let out = Command::new("gcloud")
        .args(args)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if text.is_empty() || text == "(unset)" {
        None
    } else {
        Some(text)
    }
}

/// Returns curated late-2026 coding and agentic model presets for Colab GPUs
/// (T4 16GB, L4 24GB, A100 40/80GB, H100 80GB, G4 96GB).
pub fn colab_model_presets() -> Vec<ColabModelPreset> {
    vec![
        ColabModelPreset {
            id: "auto".to_string(),
            label: "Auto (Best for GPU)".to_string(),
            min_vram_gb: 12,
            preferred_engine: "auto".to_string(),
            served_name: "auto".to_string(),
            hf_repo: None,
            notes: "Picks Qwen4-opencode (70GB+), Qwen4-Agentic387 (35GB+), gemma-4-26B (20GB+), or gemma-4-12B-agentic-v2 (T4 16GB).".to_string(),
        },
        ColabModelPreset {
            id: "qwen4-agentic387".to_string(),
            label: "Qwen4-35B-A3B-Agentic387".to_string(),
            min_vram_gb: 35,
            preferred_engine: "llama.cpp".to_string(),
            served_name: "Qwen4-35B-A3B-Agentic387".to_string(),
            hf_repo: Some("nerkyor/Qwen4-35B-A3B-Agentic387".to_string()),
            notes: "35B MoE / 3B active RLOO agentic coding post-train (31.5 GB GGUF or FP8).".to_string(),
        },
        ColabModelPreset {
            id: "qwen4-opencode".to_string(),
            label: "Qwen4-35B-A3B-opencode Q8".to_string(),
            min_vram_gb: 70,
            preferred_engine: "llama.cpp".to_string(),
            served_name: "Qwen4-35B-A3B-opencode".to_string(),
            hf_repo: Some("harness-hub/Qwen4-35B-A3B-opencode-adapted-GGUF".to_string()),
            notes: "Official HF GRPO coding-harness upgrade (-24% to -45% tokens on SWE-bench Pro / TB 2.1).".to_string(),
        },
        ColabModelPreset {
            id: "agent-venus-35b".to_string(),
            label: "Agent-Venus-35BA3B".to_string(),
            min_vram_gb: 40,
            preferred_engine: "llama.cpp".to_string(),
            served_name: "Agent-Venus-35BA3B".to_string(),
            hf_repo: Some("bartowski/Agent-Venus-35BA3B-GGUF".to_string()),
            notes: "InclusionAI agentic/MCP/terminal post-train beating base Qwen4-35B on 19/20 benchmarks.".to_string(),
        },
        ColabModelPreset {
            id: "qwen3.8-flash-coder".to_string(),
            label: "Qwen3.8-Flash-Next-Coder".to_string(),
            min_vram_gb: 35,
            preferred_engine: "llama.cpp".to_string(),
            served_name: "Qwen3.8-Flash-Next-Coder".to_string(),
            hf_repo: Some("ISTA-DASLab/Qwen3.8-Flash-Next-GSQ-RCO-Coder-GGUF".to_string()),
            notes: "176.9B MoE pruned 50% for code (29.6 GB GPU + 28.8 GB n-gram; 79.2 SWE-bench / 87.4 LCB v6).".to_string(),
        },
        ColabModelPreset {
            id: "qwen3.8-27b-coder390".to_string(),
            label: "Qwen3.8-27B-Coder390".to_string(),
            min_vram_gb: 22,
            preferred_engine: "llama.cpp".to_string(),
            served_name: "Qwen3.8-27B-Coder390".to_string(),
            hf_repo: Some("nerkyor/Qwen3.8-27B-Coder390-EfficientThink-Opus5.5-GPT6Astra-Grok4.7-DSV4Pro-K3-SFT-RLOO-MTP-DFlash2".to_string()),
            notes: "Proven 72% verified pass rate on Colab (19.6 GB GGUF or INT4/W4A16 vLLM).".to_string(),
        },
        ColabModelPreset {
            id: "muse-coder393".to_string(),
            label: "Muse-Glimmer-30B-Coder393".to_string(),
            min_vram_gb: 22,
            preferred_engine: "llama.cpp".to_string(),
            served_name: "Muse-Glimmer-1.5-30B-Coder393".to_string(),
            hf_repo: Some("nerkyor/Muse-Glimmer-1.5-30B-Coder393-EfficientThink".to_string()),
            notes: "30B dense RLOO coder cutting thinking bloat 34% (91.85% parity / 17.9 GB GGUF).".to_string(),
        },
        ColabModelPreset {
            id: "gemma4-26b".to_string(),
            label: "gemma-4-26B-A4B-it".to_string(),
            min_vram_gb: 20,
            preferred_engine: "llama.cpp".to_string(),
            served_name: "gemma-4-26B-A4B-it".to_string(),
            hf_repo: Some("unsloth/gemma-4-26B-A4B-it-GGUF".to_string()),
            notes: "26B MoE / 4B active — top verified coding pass rate (16.6 GB MXFP4_MOE or AWQ-4bit).".to_string(),
        },
        ColabModelPreset {
            id: "ornith-35b".to_string(),
            label: "Ornith-1.5-35B-A3B".to_string(),
            min_vram_gb: 24,
            preferred_engine: "llama.cpp".to_string(),
            served_name: "Ornith-1.5-35B-A3B".to_string(),
            hf_repo: Some("ornith-ai/Ornith-1.5-35B-A3B-GGUF".to_string()),
            notes: "High-throughput 35B MoE / 3B active coding workhorse (21.7 GB Q4_K_M).".to_string(),
        },
        ColabModelPreset {
            id: "gemma4-12b-agentic".to_string(),
            label: "gemma-4-12B-agentic-v2 (T4)".to_string(),
            min_vram_gb: 12,
            preferred_engine: "llama.cpp".to_string(),
            served_name: "gemma-4-12B-agentic-v2".to_string(),
            hf_repo: Some("yuxinlu1/gemma-4-12B-agentic-fable5-composer2.5-v2-3.5x-tau2-GGUF".to_string()),
            notes: "Fable-5 + Composer-2.5 agentic coding distill (7.4 GB Q4_K_M; fits T4 16GB easily).".to_string(),
        },
        ColabModelPreset {
            id: "qwen3.5-9b".to_string(),
            label: "Qwen3.5-9B (T4)".to_string(),
            min_vram_gb: 10,
            preferred_engine: "llama.cpp".to_string(),
            served_name: "Qwen3.5-9B".to_string(),
            hf_repo: Some("unsloth/Qwen3.5-9B-GGUF".to_string()),
            notes: "Compact fast coder for React/TSX/Python modules (6.0 GB GGUF or AWQ on T4 16GB).".to_string(),
        },
        ColabModelPreset {
            id: "ornith-9b".to_string(),
            label: "Ornith-1.5-9B (T4)".to_string(),
            min_vram_gb: 10,
            preferred_engine: "llama.cpp".to_string(),
            served_name: "Ornith-1.5-9B".to_string(),
            hf_repo: Some("ornith-ai/Ornith-1.5-9B-GGUF".to_string()),
            notes: "Strong 9B coding model at full Q8_0 on T4 16GB (9.8 GB).".to_string(),
        },
    ]
}

fn find_colab_cli_path() -> Option<PathBuf> {
    if let Ok(out) = Command::new("which")
        .arg("colab")
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        && out.status.success()
    {
        let p = String::from_utf8_lossy(&out.stdout).trim().to_string();
        if !p.is_empty() {
            return Some(PathBuf::from(p));
        }
    }
    if let Ok(home) = std::env::var("HOME") {
        let local_bin = PathBuf::from(home).join(".local/bin/colab");
        if local_bin.is_file() {
            return Some(local_bin);
        }
    }
    None
}

/// Checks whether Google's official `google-colab-cli` (`colab`) binary is installed.
pub fn is_colab_cli_installed() -> bool {
    find_colab_cli_path().is_some()
}

/// Reads locally known `google-colab-cli` session names from `~/.config/colab-cli/sessions.json`
/// without making blocking network requests.
pub fn list_local_colab_cli_sessions() -> Vec<String> {
    let base = std::env::var("XDG_CONFIG_HOME")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .map(PathBuf::from)
        .or_else(|| std::env::var("HOME").ok().map(|h| PathBuf::from(h).join(".config")));
    let Some(cfg_root) = base else {
        return Vec::new();
    };
    let path = cfg_root.join("colab-cli/sessions.json");
    let Ok(raw) = std::fs::read_to_string(path) else {
        return Vec::new();
    };
    let Ok(val) = serde_json::from_str::<serde_json::Value>(&raw) else {
        return Vec::new();
    };
    let mut names = Vec::new();
    if let Some(obj) = val.get("sessions").and_then(|v| v.as_object()).or_else(|| val.as_object()) {
        for (k, v) in obj {
            if v.is_object() && !k.starts_with('_') {
                names.push(k.clone());
            }
        }
    }
    names.sort();
    names
}

fn sanitize_colab_token(raw: &str, max_len: usize) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > max_len {
        return None;
    }
    if trimmed
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'/' | b':'))
    {
        Some(trimmed.to_string())
    } else {
        None
    }
}

pub fn validate_colab_launch_request(
    req: &ColabLaunchRequest,
) -> Result<(String, String, String, String, String, String), String> {
    let gpu = req.gpu.trim().to_ascii_uppercase();
    let gpu = if gpu.is_empty() || gpu == "AUTO" {
        "auto".to_string()
    } else if matches!(gpu.as_str(), "T4" | "L4" | "G4" | "A100" | "H100") {
        gpu
    } else {
        return Err(format!(
            "Unsupported Colab GPU '{gpu}'. Use auto, T4, L4, G4, A100, or H100."
        ));
    };

    let model = sanitize_colab_token(
        if req.model.trim().is_empty() {
            "auto"
        } else {
            req.model.trim()
        },
        180,
    )
    .ok_or_else(|| "Invalid Colab model preset or HuggingFace repo ID.".to_string())?;

    let engine = req.engine.trim().to_ascii_lowercase();
    let engine = if engine.is_empty() {
        "auto".to_string()
    } else if matches!(engine.as_str(), "auto" | "llama.cpp" | "vllm" | "ollama") {
        engine
    } else {
        return Err(format!(
            "Unsupported Colab engine '{engine}'. Use auto, llama.cpp, vllm, or ollama."
        ));
    };

    let tunnel = req.tunnel.trim().to_ascii_lowercase();
    let tunnel = if tunnel.is_empty() {
        "ssh".to_string()
    } else if matches!(tunnel.as_str(), "ssh" | "cloudflared" | "tailscale") {
        tunnel
    } else {
        return Err(format!(
            "Unsupported Colab tunnel '{tunnel}'. Use ssh, cloudflared, or tailscale."
        ));
    };

    let session = sanitize_colab_token(
        req.session.as_deref().unwrap_or(DEFAULT_COLAB_SESSION),
        48,
    )
    .ok_or_else(|| "Invalid Colab session name.".to_string())?;

    let node_name = sanitize_colab_token(req.node_name.as_deref().unwrap_or("colab"), 48)
        .filter(|s| !s.contains('/'))
        .ok_or_else(|| "Invalid Murmur node name.".to_string())?;

    Ok((gpu, model, engine, tunnel, session, node_name))
}

fn colab_state_dir() -> PathBuf {
    let base = std::env::var("XDG_STATE_HOME")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .map(PathBuf::from)
        .or_else(|| std::env::var("HOME").ok().map(|h| PathBuf::from(h).join(".local/state")))
        .unwrap_or_else(|| PathBuf::from("/tmp"));
    let dir = base.join("murmur/colab");
    let _ = std::fs::create_dir_all(&dir);
    dir
}

fn resolve_colab_launcher_script() -> Result<PathBuf, String> {
    if let Ok(cwd) = std::env::current_dir() {
        let candidate = cwd.join("contrib/colab_launch.py");
        if candidate.is_file() {
            return Ok(candidate);
        }
    }
    if let Ok(exe) = std::env::current_exe() {
        for anc in exe.ancestors().take(5) {
            let candidate = anc.join("contrib/colab_launch.py");
            if candidate.is_file() {
                return Ok(candidate);
            }
        }
    }
    let fallback = colab_state_dir().join("colab_launch.py");
    std::fs::write(&fallback, EMBEDDED_COLAB_LAUNCHER)
        .map_err(|e| format!("Failed to materialize bundled colab_launch.py: {e}"))?;
    Ok(fallback)
}

/// Launches a headless Google Colab GPU worker via `google-colab-cli` (`contrib/colab_launch.py`).
/// The launcher provisions the GPU, starts the server, opens a native SSH (or fallback) tunnel,
/// and automatically posts back to `/api/v1/google/colab/connect` once `/v1/models` is ready.
pub fn launch_colab_gpu_headless(
    req: &ColabLaunchRequest,
    gateway_port: u16,
) -> ColabLaunchResponse {
    let (gpu, model, engine, tunnel, session, node_name) =
        match validate_colab_launch_request(req) {
            Ok(v) => v,
            Err(msg) => {
                return ColabLaunchResponse {
                    ok: false,
                    started: false,
                    session: req
                        .session
                        .clone()
                        .unwrap_or_else(|| DEFAULT_COLAB_SESSION.to_string()),
                    gpu: req.gpu.clone(),
                    model: req.model.clone(),
                    engine: req.engine.clone(),
                    tunnel: req.tunnel.clone(),
                    log_path: None,
                    message: msg,
                };
            }
        };

    if !is_colab_cli_installed() {
        return ColabLaunchResponse {
            ok: false,
            started: false,
            session,
            gpu,
            model,
            engine,
            tunnel,
            log_path: None,
            message: format!(
                "google-colab-cli (`colab`) is not installed. Run `{COLAB_CLI_INSTALL_CMD}` once, or use Open in Colab."
            ),
        };
    }

    let script = match resolve_colab_launcher_script() {
        Ok(p) => p,
        Err(msg) => {
            return ColabLaunchResponse {
                ok: false,
                started: false,
                session,
                gpu,
                model,
                engine,
                tunnel,
                log_path: None,
                message: msg,
            };
        }
    };

    let log_path = colab_state_dir().join(format!("{session}.launch.log"));
    let log_file = match std::fs::File::create(&log_path) {
        Ok(f) => f,
        Err(err) => {
            return ColabLaunchResponse {
                ok: false,
                started: false,
                session,
                gpu,
                model,
                engine,
                tunnel,
                log_path: None,
                message: format!("Could not open launch log: {err}"),
            };
        }
    };
    let log_err = log_file
        .try_clone()
        .unwrap_or_else(|_| std::fs::File::create(&log_path).expect("reopen launch log"));

    let mut cmd = Command::new("python3");
    cmd.arg(&script)
        .arg("--gpu")
        .arg(&gpu)
        .arg("--model")
        .arg(&model)
        .arg("--engine")
        .arg(&engine)
        .arg("--tunnel")
        .arg(&tunnel)
        .arg("--session")
        .arg(&session)
        .arg("--node-name")
        .arg(&node_name)
        .arg("--murmur-url")
        .arg(format!("http://127.0.0.1:{gateway_port}"))
        .arg("--detach")
        .stdin(Stdio::null())
        .stdout(Stdio::from(log_file))
        .stderr(Stdio::from(log_err));
    if req.high_mem {
        cmd.arg("--high-mem");
    }

    match cmd.spawn() {
        Ok(_) => ColabLaunchResponse {
            ok: true,
            started: true,
            session: session.clone(),
            gpu: gpu.clone(),
            model: model.clone(),
            engine: engine.clone(),
            tunnel: tunnel.clone(),
            log_path: Some(log_path.display().to_string()),
            message: format!(
                "Launching headless Colab GPU ({gpu} · {model} via {tunnel}). It will auto-connect to Murmur when ready."
            ),
        },
        Err(err) => ColabLaunchResponse {
            ok: false,
            started: false,
            session,
            gpu,
            model,
            engine,
            tunnel,
            log_path: Some(log_path.display().to_string()),
            message: format!("Failed to spawn Colab launcher: {err}"),
        },
    }
}

/// Stops any local SSH forward and releases the remote Colab GPU VM via `colab_launch.py --stop`.
pub fn stop_colab_gpu_headless(session_opt: Option<&str>) -> ColabStopResponse {
    let Some(session) = sanitize_colab_token(session_opt.unwrap_or(DEFAULT_COLAB_SESSION), 48) else {
        return ColabStopResponse {
            ok: false,
            session: session_opt.unwrap_or(DEFAULT_COLAB_SESSION).to_string(),
            message: "Invalid Colab session name.".to_string(),
        };
    };

    let Ok(script) = resolve_colab_launcher_script() else {
        return ColabStopResponse {
            ok: false,
            session,
            message: "Could not locate colab_launch.py".to_string(),
        };
    };

    match Command::new("python3")
        .arg(&script)
        .arg("--stop")
        .arg("--session")
        .arg(&session)
        .stdin(Stdio::null())
        .output()
    {
        Ok(out) if out.status.success() => ColabStopResponse {
            ok: true,
            session: session.clone(),
            message: format!("Stopped Colab GPU session '{session}' and local tunnel."),
        },
        Ok(out) => {
            let detail = String::from_utf8_lossy(&out.stderr).trim().to_string();
            let stdout = String::from_utf8_lossy(&out.stdout).trim().to_string();
            let msg = if !detail.is_empty() { detail } else { stdout };
            ColabStopResponse {
                ok: false,
                session,
                message: if msg.is_empty() {
                    "colab stop returned a non-zero exit code".to_string()
                } else {
                    msg
                },
            }
        }
        Err(err) => ColabStopResponse {
            ok: false,
            session,
            message: format!("Failed to run Colab stop: {err}"),
        },
    }
}

/// Checks whether the official Google Cloud CLI (`gcloud`) is installed on PATH.
pub fn is_gcloud_installed() -> bool {
    Command::new("gcloud")
        .arg("--version")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

/// Resolves a fresh OAuth2 access token from official `gcloud auth application-default
/// print-access-token`, cached in memory for 45 minutes (never written to disk or logged).
pub fn resolve_gcloud_adc_token() -> Option<SecretString> {
    if let Ok(guard) = cache_lock().lock()
        && let Some(ref cached) = *guard
        && cached.fetched_at.elapsed() < ADC_TOKEN_TTL
    {
        return Some(cached.token.clone());
    }

    let raw = run_gcloud_capture(&["auth", "application-default", "print-access-token"])?;
    let secret = SecretString::new(raw);
    if let Ok(mut guard) = cache_lock().lock() {
        *guard = Some(CachedAdcToken {
            token: secret.clone(),
            fetched_at: Instant::now(),
        });
    }
    Some(secret)
}

/// Resolves an endpoint API key from either official Google `GCLOUD_ADC` OAuth2 credentials
/// or standard environment / `secrets.env` variables.
pub fn resolve_node_api_key(config: &AppConfig, env_key: &str) -> Option<SecretString> {
    let trimmed = env_key.trim();
    if trimmed.eq_ignore_ascii_case(GCLOUD_ADC_ENV_MARKER) {
        return resolve_gcloud_adc_token();
    }
    config.resolve_env_secret(trimmed)
}

/// Computes the official Vertex AI OpenAI-compatible chat completions base URL for a GCP project/region.
pub fn build_vertex_openai_url(project_id: &str, region: &str) -> String {
    let r = if region.trim().is_empty() {
        DEFAULT_VERTEX_REGION
    } else {
        region.trim()
    };
    format!(
        "https://{r}-aiplatform.googleapis.com/v1beta1/projects/{}/locations/{r}/endpoints/openapi",
        project_id.trim()
    )
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedColabConnect {
    pub url: String,
    pub api_key: Option<String>,
}

fn trim_url_token(raw: &str) -> &str {
    raw.trim_matches(|c: char| {
        c.is_whitespace()
            || matches!(
                c,
                '"' | '\'' | '`' | '<' | '>' | '(' | ')' | '[' | ']' | '{' | '}' | ',' | ';' | '|'
            )
    })
}

fn normalize_colab_v1_url(raw_url: &str) -> Result<String, String> {
    let trimmed = trim_url_token(raw_url);
    let lower = trimmed.to_ascii_lowercase();
    if !(lower.starts_with("http://") || lower.starts_with("https://")) {
        return Err("Colab URL must start with http:// or https://".to_string());
    }
    let without_fragment = trimmed.split('#').next().unwrap_or(trimmed);
    let without_query = without_fragment.split('?').next().unwrap_or(without_fragment);
    let mut base = without_query.trim_end_matches('/').to_string();
    for suffix in ["/v1/chat/completions", "/v1/models", "/chat/completions", "/models"] {
        if base.to_ascii_lowercase().ends_with(suffix) {
            base.truncate(base.len() - suffix.len());
            base = base.trim_end_matches('/').to_string();
        }
    }
    if base.len() <= "https://".len() {
        return Err("Colab URL is missing a host".to_string());
    }
    if !base.to_ascii_lowercase().ends_with("/v1") {
        base.push_str("/v1");
    }
    Ok(base)
}

fn clean_key_candidate(raw: &str) -> Option<String> {
    let tok = trim_url_token(raw);
    if tok.len() >= 12
        && tok.len() <= 256
        && !tok.contains("://")
        && tok
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'+' | b'/' | b'='))
    {
        Some(tok.to_string())
    } else {
        None
    }
}

/// Parses a 1-paste Colab connection payload from any of:
/// 1. `murmur-colab://https://<slug>.trycloudflare.com/v1#<API_KEY>`
/// 2. Raw Colab notebook cell output containing both `API_KEY...: <key>` and a tunnel URL
/// 3. Plain `https://<slug>.trycloudflare.com` / `http://127.0.0.1:8000` (optionally with key)
pub fn parse_colab_connect_input(raw: &str) -> Result<ParsedColabConnect, String> {
    let text = raw.trim();
    if text.is_empty() {
        return Err(
            "Paste a murmur-colab:// link, a trycloudflare.com URL, or the Colab cell output."
                .to_string(),
        );
    }

    // 1. Check for our 1-line `murmur-colab://...` URI anywhere in the pasted text.
    for token in text.split_whitespace() {
        let cleaned = trim_url_token(token);
        if let Some(rest) = cleaned
            .strip_prefix("murmur-colab://")
            .or_else(|| cleaned.strip_prefix("MURMUR-COLAB://"))
        {
            let (url_part, key_part) = match rest.split_once('#') {
                Some((u, k)) => (u, clean_key_candidate(k)),
                None => (rest, None),
            };
            let url = normalize_colab_v1_url(url_part)?;
            return Ok(ParsedColabConnect {
                url,
                api_key: key_part,
            });
        }
    }

    // 2. Scan for any URL (preferring trycloudflare.com / ngrok / non-docs endpoints over cloudflare docs links).
    let mut best_url: Option<String> = None;
    let mut fallback_url: Option<String> = None;
    let mut fragment_key: Option<String> = None;

    for token in text.split_whitespace() {
        let cleaned = trim_url_token(token);
        let lower = cleaned.to_ascii_lowercase();
        if !(lower.starts_with("http://") || lower.starts_with("https://")) {
            continue;
        }
        // Skip informational docs/terms links printed by cloudflared banners.
        if lower.contains("cloudflare.com/")
            || lower.contains("developers.cloudflare.com")
            || lower.contains("github.com/quic-go")
        {
            continue;
        }
        let frag_k = cleaned
            .split_once('#')
            .and_then(|(_, k)| clean_key_candidate(k));
        if let Ok(norm) = normalize_colab_v1_url(cleaned) {
            if lower.contains("trycloudflare.com")
                || lower.contains("pinggy.link")
                || lower.contains(".ts.net")
                || lower.starts_with("http://100.")
                || lower.contains("ngrok")
                || lower.contains("127.0.0.1")
                || lower.contains("localhost")
            {
                best_url = Some(norm);
                if frag_k.is_some() {
                    fragment_key = frag_k;
                }
                break;
            } else if fallback_url.is_none() {
                fallback_url = Some(norm);
                if frag_k.is_some() {
                    fragment_key = frag_k;
                }
            }
        }
    }

    let url = best_url.or(fallback_url).ok_or_else(|| {
        "No Colab tunnel URL found. Copy the murmur-colab:// line or https://...trycloudflare.com URL from Cell 3."
            .to_string()
    })?;

    // 3. Extract optional API key from `API_KEY ...: <val>`, `Bearer <val>`, or standalone token.
    let mut api_key = fragment_key;
    if api_key.is_none() {
        for line in text.lines() {
            let lower = line.to_ascii_lowercase();
            if lower.contains("api_key") || lower.contains("api key") {
                if let Some((_, after)) = line.rsplit_once(':')
                    && let Some(k) = clean_key_candidate(after)
                {
                    api_key = Some(k);
                    break;
                }
                if let Some((_, after)) = line.rsplit_once('=')
                    && let Some(k) = clean_key_candidate(after)
                {
                    api_key = Some(k);
                    break;
                }
            }
            if let Some(pos) = lower.find("bearer ")
                && let Some(first) = line[pos + 7..].split_whitespace().next()
                && let Some(k) = clean_key_candidate(first)
            {
                api_key = Some(k);
                break;
            }
        }
    }
    // Support compact two-item pastes (`<url> <key>` or `<key>\n<url>`).
    if api_key.is_none() {
        let non_url_tokens: Vec<&str> = text
            .split_whitespace()
            .filter(|t| {
                let l = trim_url_token(t).to_ascii_lowercase();
                !(l.starts_with("http://") || l.starts_with("https://"))
            })
            .collect();
        if non_url_tokens.len() == 1 {
            api_key = clean_key_candidate(non_url_tokens[0]);
        }
    }

    Ok(ParsedColabConnect { url, api_key })
}

/// Probes an OpenAI-compatible Colab endpoint `/models` with automatic retry backoff
/// to absorb newly-created `trycloudflare.com` DNS propagation delays.
pub async fn probe_colab_endpoint(
    http: &reqwest::Client,
    v1_url: &str,
    api_key: Option<&str>,
    max_attempts: usize,
) -> (bool, Vec<String>, f64, Option<String>) {
    let models_url = format!("{}/models", v1_url.trim_end_matches('/'));
    let attempts = max_attempts.max(1);
    let mut last_err: Option<String> = None;
    let mut last_latency = 0.0;

    for attempt in 0..attempts {
        if attempt > 0 {
            let wait_secs = (attempt as u64 + 1).min(4);
            tokio::time::sleep(Duration::from_secs(wait_secs)).await;
        }
        let started = Instant::now();
        let mut req = http
            .get(&models_url)
            .header(reqwest::header::USER_AGENT, crate::state::GATEWAY_USER_AGENT)
            .timeout(Duration::from_secs(6));
        if let Some(key) = api_key
            && !key.trim().is_empty()
        {
            req = req.bearer_auth(key.trim());
        }
        match req.send().await {
            Ok(resp) => {
                last_latency = started.elapsed().as_secs_f64() * 1_000.0;
                let code = resp.status();
                if code.is_success() {
                    let models = resp.json::<serde_json::Value>().await.ok()
                        .and_then(|v| crate::backends::parse_remote_models_payload(&v, false));
                    if let Some(models) = models {
                        return (true, models, last_latency, None);
                    }
                    last_err = Some("invalid model list".into());
                    continue;
                }
                if code == reqwest::StatusCode::UNAUTHORIZED
                    || code == reqwest::StatusCode::FORBIDDEN
                {
                    return (
                        false,
                        Vec::new(),
                        last_latency,
                        Some(format!(
                            "Colab endpoint rejected the API key (HTTP {}). Re-copy the murmur-colab:// line from Cell 3.",
                            code.as_u16()
                        )),
                    );
                }
                last_err = Some(format!("HTTP {}", code.as_u16()));
            }
            Err(err) => {
                last_latency = started.elapsed().as_secs_f64() * 1_000.0;
                last_err = Some(if err.is_timeout() {
                    "timed out waiting for tunnel".to_string()
                } else {
                    err.without_url().to_string()
                });
            }
        }
    }

    (false, Vec::new(), last_latency, last_err)
}

/// Probes official Google Cloud CLI (`gcloud` ADC), Google AI Studio API key status,
/// and Google Colab GPU availability (configured `colab` remote tunnel OR local `127.0.0.1:8000`).
pub async fn probe_google_cloud_status(
    http: &reqwest::Client,
    config: &AppConfig,
) -> GoogleCloudStatusResponse {
    let ai_studio_key_set = config.resolve_env_secret("GEMINI_API_KEY").is_some()
        || config.resolve_env_secret("GOOGLE_API_KEY").is_some();

    let configured_colab = config
        .effective_remote_nodes()
        .into_iter()
        .find(|n| n.name.eq_ignore_ascii_case("colab"));

    let (colab_local_online, colab_connected_url, colab_models) =
        if let Some(ref node) = configured_colab {
            let api_key = node
                .api_key_env
                .as_deref()
                .and_then(|k| resolve_node_api_key(config, k))
                .map(|s| s.expose().to_string());
            let base = node.openai_endpoint_url("");
            let base_v1 = base.trim_end_matches('/').to_string();
            let (ok, models, _, _) =
                probe_colab_endpoint(http, &base_v1, api_key.as_deref(), 1).await;
            // A different server on the default local port cannot confirm this node.
            (ok, Some(node.url.clone()), models)
        } else {
            let api_key = resolve_node_api_key(config, COLAB_API_KEY_ENV)
                .map(|s| s.expose().to_string());
            let (loc_ok, loc_models, _, _) =
                probe_colab_endpoint(http, "http://127.0.0.1:8000/v1", api_key.as_deref(), 1).await;
            (
                loc_ok,
                loc_ok.then(|| "http://127.0.0.1:8000/v1".to_string()),
                loc_models,
            )
        };

    let gcloud_info = tokio::task::spawn_blocking(|| {
        if !is_gcloud_installed() {
            return (false, false, None, None, DEFAULT_VERTEX_REGION.to_string());
        }
        let account = run_gcloud_capture(&[
            "auth",
            "list",
            "--filter=status:ACTIVE",
            "--format=value(account)",
        ])
        .and_then(|s| s.lines().next().map(str::trim).map(str::to_string));
        let project_id = run_gcloud_capture(&["config", "get-value", "project"]);
        let region = run_gcloud_capture(&["config", "get-value", "ai/region"])
            .or_else(|| run_gcloud_capture(&["config", "get-value", "compute/region"]))
            .unwrap_or_else(|| DEFAULT_VERTEX_REGION.to_string());
        let authenticated = resolve_gcloud_adc_token().is_some();
        (true, authenticated, account, project_id, region)
    })
    .await
    .unwrap_or((false, false, None, None, DEFAULT_VERTEX_REGION.to_string()));

    let (gcloud_installed, authenticated, account, project_id, region) = gcloud_info;
    let vertex_openai_url = project_id
        .as_deref()
        .map(|pid| build_vertex_openai_url(pid, &region));
    let (colab_cli_installed, colab_cli_sessions) = tokio::task::spawn_blocking(|| {
        (is_colab_cli_installed(), list_local_colab_cli_sessions())
    })
    .await
    .unwrap_or((false, Vec::new()));

    GoogleCloudStatusResponse {
        gcloud_installed,
        authenticated,
        account,
        project_id,
        region,
        vertex_openai_url,
        colab_notebook_url: COLAB_NOTEBOOK_URL.to_string(),
        colab_local_online,
        colab_connected_url,
        colab_models,
        colab_cli_installed,
        colab_cli_sessions,
        colab_presets: colab_model_presets(),
        ai_studio_key_set,
        ai_studio_key_url: AI_STUDIO_KEY_URL.to_string(),
        gcloud_install_url: GCLOUD_INSTALL_URL.to_string(),
    }
}

/// Returns the official `gcloud` CLI arguments used to mint Application Default Credentials
/// carrying all four scopes required by both Vertex AI and headless `google-colab-cli`.
pub fn gcloud_adc_login_args() -> Vec<String> {
    vec![
        "auth".to_string(),
        "application-default".to_string(),
        "login".to_string(),
        format!("--scopes={COLAB_OAUTH_SCOPES}"),
    ]
}

/// Launches the official browser-based `gcloud auth application-default login` flow with the
/// 4-scope bundle required by Vertex AI and `google-colab-cli` (`colab --auth=adc`).
/// Never stores or logs OAuth tokens; delegates credential handling strictly to Google's CLI.
pub fn trigger_gcloud_adc_login() -> GoogleLoginResponse {
    if !is_gcloud_installed() {
        return GoogleLoginResponse {
            ok: false,
            started: false,
            message: "Google Cloud CLI (gcloud) is not installed yet — click Install gcloud to set it up.".to_string(),
            install_url: Some(GCLOUD_INSTALL_URL.to_string()),
        };
    }

    // Clear stale cached token before starting fresh login.
    if let Ok(mut guard) = cache_lock().lock() {
        *guard = None;
    }

    match Command::new("gcloud")
        .args(gcloud_adc_login_args())
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
    {
        Ok(_) => GoogleLoginResponse {
            ok: true,
            started: true,
            message: "Opened Google sign-in (Vertex AI + Colab scopes). Complete login, then click Refresh.".to_string(),
            install_url: None,
        },
        Err(err) => GoogleLoginResponse {
            ok: false,
            started: false,
            message: format!("Could not launch gcloud login: {err}"),
            install_url: Some(GCLOUD_INSTALL_URL.to_string()),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn colab_requires_a_recognizable_model_catalog() {
        use axum::{Router, routing::get};
        let app = Router::new()
            .route("/bad/models", get(|| async { "<html>sign in</html>" }))
            .route("/ok/models", get(|| async { r#"{"data":[{"id":"qwen"}]}"# }));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let http = reqwest::Client::new();
        assert!(!probe_colab_endpoint(&http, &format!("{base}/bad"), None, 1).await.0);
        assert_eq!(probe_colab_endpoint(&http, &format!("{base}/ok"), None, 1).await.1, ["qwen"]);
    }

    #[test]
    fn vertex_openai_url_formats_project_and_default_region() {
        assert_eq!(
            build_vertex_openai_url("my-gcp-proj", ""),
            "https://us-central1-aiplatform.googleapis.com/v1beta1/projects/my-gcp-proj/locations/us-central1/endpoints/openapi"
        );
        assert_eq!(
            build_vertex_openai_url("my-gcp-proj", "europe-west4"),
            "https://europe-west4-aiplatform.googleapis.com/v1beta1/projects/my-gcp-proj/locations/europe-west4/endpoints/openapi"
        );
    }

    #[test]
    fn parse_colab_connect_input_handles_uri_raw_output_and_plain_url() {
        // 1. 1-line murmur-colab:// URI
        let p1 = parse_colab_connect_input(
            "murmur-colab://https://wage-aviation-python-earn.trycloudflare.com/v1#TestSecretKey123456",
        )
        .unwrap();
        assert_eq!(
            p1.url,
            "https://wage-aviation-python-earn.trycloudflare.com/v1"
        );
        assert_eq!(p1.api_key.as_deref(), Some("TestSecretKey123456"));

        // 2. Raw copy-pasted Colab notebook cell output with cloudflared banner links
        let raw_cell = concat!(
            "API_KEY (paste into Murmur Providers): DemoKeyAbc1234567890\n",
            "2026-12-25 INF Visit https://www.cloudflare.com/website-terms/ for terms\n",
            "2026-12-25 INF |  https://cool-gpu-demo-link.trycloudflare.com  |\n",
        );
        let p2 = parse_colab_connect_input(raw_cell).unwrap();
        assert_eq!(p2.url, "https://cool-gpu-demo-link.trycloudflare.com/v1");
        assert_eq!(p2.api_key.as_deref(), Some("DemoKeyAbc1234567890"));

        // 3. Plain URL without /v1 or with /v1/models
        let p3 = parse_colab_connect_input("http://127.0.0.1:8000/v1/models").unwrap();
        assert_eq!(p3.url, "http://127.0.0.1:8000/v1");
        assert_eq!(p3.api_key, None);

        // 4. Two-token paste (key + url)
        let p4 = parse_colab_connect_input(
            "PlainTokenValue12345 https://fast-box.trycloudflare.com",
        )
        .unwrap();
        assert_eq!(p4.url, "https://fast-box.trycloudflare.com/v1");
        assert_eq!(p4.api_key.as_deref(), Some("PlainTokenValue12345"));

        // 5. Tailscale userspace IP & Pinggy backup tunnel URLs
        let p5 = parse_colab_connect_input(
            "murmur-colab://http://100.88.12.4:8000/v1#TailnetKey123456",
        )
        .unwrap();
        assert_eq!(p5.url, "http://100.88.12.4:8000/v1");
        assert_eq!(p5.api_key.as_deref(), Some("TailnetKey123456"));

        let p6 = parse_colab_connect_input(
            "API_KEY: PinggySecret9999\nhttps://abc123.a.free.pinggy.link",
        )
        .unwrap();
        assert_eq!(p6.url, "https://abc123.a.free.pinggy.link/v1");
        assert_eq!(p6.api_key.as_deref(), Some("PinggySecret9999"));

        // 6. Rejects empty or non-HTTP input
        assert!(parse_colab_connect_input("   ").is_err());
        assert!(parse_colab_connect_input("file:///etc/passwd").is_err());
    }

    #[test]
    fn colab_presets_contain_modern_2026_models_and_no_legacy_qwen25() {
        let presets = colab_model_presets();
        assert!(presets.len() >= 10);
        assert_eq!(presets[0].id, "auto");
        for p in &presets {
            let blob = format!("{} {} {:?} {}", p.id, p.label, p.hf_repo, p.notes).to_ascii_lowercase();
            assert!(!blob.contains("qwen2.5"), "legacy Qwen2.5 found in preset {}", p.id);
            assert!(!blob.contains("llama-3.1-8b"), "legacy Llama-3.1-8B found in preset {}", p.id);
        }
        assert!(presets.iter().any(|p| p.id == "qwen4-agentic387"));
        assert!(presets.iter().any(|p| p.id == "gemma4-26b"));
        assert!(presets.iter().any(|p| p.id == "qwen3.8-flash-coder"));
        assert!(presets.iter().any(|p| p.id == "gemma4-12b-agentic"));
    }

    #[test]
    fn gcloud_adc_login_includes_colaboratory_scope() {
        let args = gcloud_adc_login_args();
        let scope_arg = args.iter().find(|a| a.starts_with("--scopes=")).expect("scopes flag");
        assert!(scope_arg.contains("https://www.googleapis.com/auth/colaboratory"));
        assert!(scope_arg.contains("https://www.googleapis.com/auth/cloud-platform"));
        assert!(scope_arg.contains("https://www.googleapis.com/auth/userinfo.email"));
        assert!(scope_arg.contains("openid"));
    }

    #[test]
    fn validate_colab_launch_request_rejects_shell_injection_and_bad_gpus() {
        let ok = validate_colab_launch_request(&ColabLaunchRequest {
            gpu: "a100".to_string(),
            model: "qwen4-agentic387".to_string(),
            engine: "llama.cpp".to_string(),
            tunnel: "ssh".to_string(),
            session: Some("murmur-gpu".to_string()),
            node_name: Some("colab".to_string()),
            high_mem: true,
        })
        .unwrap();
        assert_eq!(ok.0, "A100");
        assert_eq!(ok.3, "ssh");

        assert!(validate_colab_launch_request(&ColabLaunchRequest {
            gpu: "RTX9090".to_string(),
            model: "auto".to_string(),
            engine: "auto".to_string(),
            tunnel: "ssh".to_string(),
            session: None,
            node_name: None,
            high_mem: false,
        })
        .is_err());

        assert!(validate_colab_launch_request(&ColabLaunchRequest {
            gpu: "auto".to_string(),
            model: "foo; rm -rf /".to_string(),
            engine: "auto".to_string(),
            tunnel: "ssh".to_string(),
            session: None,
            node_name: None,
            high_mem: false,
        })
        .is_err());
    }
}
