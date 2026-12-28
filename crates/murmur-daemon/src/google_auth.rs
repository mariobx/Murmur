#![forbid(unsafe_code)]

use std::process::{Command, Stdio};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use murmur_core::{
    AppConfig, GCLOUD_ADC_ENV_MARKER, GoogleCloudStatusResponse, GoogleLoginResponse, SecretString,
};

pub const COLAB_API_KEY_ENV: &str = "COLAB_VLLM_API_KEY";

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
        ai_studio_key_set,
        ai_studio_key_url: AI_STUDIO_KEY_URL.to_string(),
        gcloud_install_url: GCLOUD_INSTALL_URL.to_string(),
    }
}

/// Launches the official browser-based `gcloud auth application-default login` flow.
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
        .args(["auth", "application-default", "login"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
    {
        Ok(_) => GoogleLoginResponse {
            ok: true,
            started: true,
            message: "Opened official Google sign-in in your browser. Complete login, then click Re-check.".to_string(),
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

        // 5. Rejects empty or non-HTTP input
        assert!(parse_colab_connect_input("   ").is_err());
        assert!(parse_colab_connect_input("file:///etc/passwd").is_err());
    }
}
