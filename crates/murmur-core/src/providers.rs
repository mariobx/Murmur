#![forbid(unsafe_code)]

use serde::{Deserialize, Serialize};

use crate::config::{AppConfig, RemoteProtocol};
use crate::engines::GCLOUD_ADC_ENV_MARKER;

/// Built-in BYOK (Bring Your Own Key) provider preset.
/// Stores ONLY official public URLs and environment-variable names — NEVER raw API keys.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProviderPreset {
    pub id: String,
    pub label: String,
    pub default_url: String,
    pub protocol: RemoteProtocol,
    /// Ordered candidate environment-variable names (first detected wins in UI quick-add).
    pub env_keys: Vec<String>,
    pub category: String,
    pub description: String,
}

/// Live status of a provider preset evaluated against the host environment / `secrets.env`
/// and `config.toml` (reports presence booleans only — NEVER exposes raw key values).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProviderStatusEntry {
    pub preset: ProviderPreset,
    pub detected_env_key: Option<String>,
    pub key_detected: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key_source: Option<String>,
    pub configured: bool,
}

/// Built-in recipe for connecting an external orchestrator (Antigravity, Claude Code,
/// ChatGPT/Codex, Cursor, Gemini CLI, Kimi, custom agent) to Murmur.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OrchestratorPreset {
    pub id: String,
    pub label: String,
    pub brand: String,
    pub category: String,
    pub summary: String,
    pub mcp_url: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hook_url: Option<String>,
    pub snippet_title: String,
    pub snippet: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auto_config_target: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub config_path_hint: Option<String>,
}

/// One-line copyable SDK integration snippet for plugging external tools into Murmur.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SdkConnectSnippet {
    pub name: String,
    pub protocol: String,
    pub env_hint: String,
}

/// Response returned by `GET /api/v1/providers`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct ProvidersResponse {
    pub gateway_base_url: String,
    pub providers: Vec<ProviderStatusEntry>,
    pub sdk_snippets: Vec<SdkConnectSnippet>,
    #[serde(default)]
    pub orchestrators: Vec<OrchestratorPreset>,
}

/// Returns the built-in catalog of official OpenAI-compatible, Anthropic, Gemini, and
/// aggregator gateway presets.
pub fn default_provider_presets() -> Vec<ProviderPreset> {
    vec![
        ProviderPreset {
            id: "kimi".to_string(),
            label: "Kimi Code".to_string(),
            default_url: "https://api.kimi.ai/coding/v1".to_string(),
            protocol: RemoteProtocol::OpenAi,
            env_keys: vec!["KIMI_API_KEY".to_string()],
            category: "Frontier".to_string(),
            description: "Kimi Code membership key for the international coding endpoint"
                .to_string(),
        },
        ProviderPreset {
            id: "zhipu-coding".to_string(),
            label: "Zhipu GLM Coding Plan".to_string(),
            default_url: "https://open.bigmodel.cn/api/coding/paas/v4".to_string(),
            protocol: RemoteProtocol::OpenAi,
            env_keys: vec!["ZHIPU_API_KEY".to_string()],
            category: "Frontier".to_string(),
            description: "OpenAI-compatible flat-rate monthly GLM Coding Plan".to_string(),
        },
        ProviderPreset {
            id: "minimax-coding".to_string(),
            label: "MiniMax (M Plan or API)".to_string(),
            default_url: "https://api.minimax.io/v1".to_string(),
            protocol: RemoteProtocol::OpenAi,
            env_keys: vec!["MINIMAX_API_KEY".to_string()],
            category: "Frontier".to_string(),
            description: "Use an M Plan key for subscription quota or a standard key for pay-as-you-go billing".to_string(),
        },
        ProviderPreset {
            id: "moonshot".to_string(),
            label: "Moonshot / Kimi API".to_string(),
            default_url: "https://api.moonshot.ai/v1".to_string(),
            protocol: RemoteProtocol::OpenAi,
            // Kimi Code membership and the API platform have separate keys and billing.
            env_keys: vec!["MOONSHOT_API_KEY".to_string()],
            category: "Frontier".to_string(),
            description: "Moonshot international pay-as-you-go API".to_string(),
        },
        ProviderPreset {
            id: "gemini".to_string(),
            label: "Google Gemini".to_string(),
            default_url: "https://generativelanguage.googleapis.com/v1beta/openai".to_string(),
            protocol: RemoteProtocol::OpenAi,
            env_keys: vec!["GEMINI_API_KEY".to_string(), "GOOGLE_API_KEY".to_string()],
            category: "Frontier".to_string(),
            description: "Google AI Studio official OpenAI-compatible + native Gemini bridge"
                .to_string(),
        },
        ProviderPreset {
            id: "vertex".to_string(),
            label: "Google Vertex AI".to_string(),
            default_url: "https://us-central1-aiplatform.googleapis.com/v1beta1/projects/PROJECT_ID/locations/us-central1/endpoints/openapi".to_string(),
            protocol: RemoteProtocol::OpenAi,
            env_keys: vec![GCLOUD_ADC_ENV_MARKER.to_string()],
            category: "Google Cloud".to_string(),
            description: "Set PROJECT_ID and region, then sign in using gcloud Application Default Credentials"
                .to_string(),
        },
        ProviderPreset {
            id: "colab".to_string(),
            label: "Google Colab GPU".to_string(),
            default_url: "http://127.0.0.1:8000/v1".to_string(),
            protocol: RemoteProtocol::OpenAi,
            env_keys: Vec::new(),
            category: "Cloud GPU".to_string(),
            description: "Interactive Colab GPU notebook via VS Code / SSH forward or tunnel"
                .to_string(),
        },
        ProviderPreset {
            id: "anthropic".to_string(),
            label: "Anthropic Claude".to_string(),
            default_url: "https://api.anthropic.com".to_string(),
            protocol: RemoteProtocol::Anthropic,
            env_keys: vec!["ANTHROPIC_API_KEY".to_string()],
            category: "Frontier".to_string(),
            description: "Native Anthropic Messages API (/v1/messages + OpenAI translation)"
                .to_string(),
        },
        ProviderPreset {
            id: "openai".to_string(),
            label: "OpenAI".to_string(),
            default_url: "https://api.openai.com/v1".to_string(),
            protocol: RemoteProtocol::OpenAi,
            env_keys: vec!["OPENAI_API_KEY".to_string()],
            category: "Frontier".to_string(),
            description: "OpenAI Chat Completions & Responses API".to_string(),
        },
        ProviderPreset {
            id: "poe".to_string(),
            label: "Poe API".to_string(),
            default_url: "https://api.poe.com/v1".to_string(),
            protocol: RemoteProtocol::OpenAi,
            env_keys: vec!["POE_API_KEY".to_string()],
            category: "Aggregator".to_string(),
            description: "Poe API key from poe.com/api/keys. Uses Poe points. No OpenCode required.".to_string(),
        },
        ProviderPreset {
            id: "openrouter".to_string(),
            label: "OpenRouter".to_string(),
            default_url: "https://openrouter.ai/api/v1".to_string(),
            protocol: RemoteProtocol::OpenAi,
            env_keys: vec!["OPENROUTER_API_KEY".to_string()],
            category: "Aggregator".to_string(),
            description: "Single key -> 300+ models (Claude, Gemini, GPT, Kimi, DeepSeek)"
                .to_string(),
        },
        ProviderPreset {
            id: "nous".to_string(),
            label: "Nous Research".to_string(),
            default_url: "https://inference-api.nousresearch.com/v1".to_string(),
            protocol: RemoteProtocol::OpenAi,
            env_keys: vec!["NOUS_API_KEY".to_string()],
            category: "Frontier".to_string(),
            description: "Nous Research Inference API (Hermes models, OpenAI-compatible)"
                .to_string(),
        },
        ProviderPreset {
            id: "deepseek".to_string(),
            label: "DeepSeek".to_string(),
            default_url: "https://api.deepseek.com/v1".to_string(),
            protocol: RemoteProtocol::OpenAi,
            env_keys: vec!["DEEPSEEK_API_KEY".to_string()],
            category: "Frontier".to_string(),
            description: "DeepSeek OpenAI-compatible reasoning & chat API".to_string(),
        },
        ProviderPreset {
            id: "groq".to_string(),
            label: "Groq".to_string(),
            default_url: "https://api.groq.com/openai/v1".to_string(),
            protocol: RemoteProtocol::OpenAi,
            env_keys: vec!["GROQ_API_KEY".to_string()],
            category: "Fast Inference".to_string(),
            description: "Groq ultra-low-latency OpenAI-compatible API".to_string(),
        },
        ProviderPreset {
            id: "xai".to_string(),
            label: "xAI / Grok".to_string(),
            default_url: "https://api.x.ai/v1".to_string(),
            protocol: RemoteProtocol::OpenAi,
            env_keys: vec!["XAI_API_KEY".to_string()],
            category: "Frontier".to_string(),
            description: "xAI Grok OpenAI-compatible API".to_string(),
        },
        ProviderPreset {
            id: "mistral".to_string(),
            label: "Mistral AI".to_string(),
            default_url: "https://api.mistral.ai/v1".to_string(),
            protocol: RemoteProtocol::OpenAi,
            env_keys: vec!["MISTRAL_API_KEY".to_string()],
            category: "Frontier".to_string(),
            description: "Mistral official OpenAI-compatible API".to_string(),
        },
        ProviderPreset {
            id: "together".to_string(),
            label: "Together AI".to_string(),
            default_url: "https://api.together.ai/v1".to_string(),
            protocol: RemoteProtocol::OpenAi,
            env_keys: vec!["TOGETHER_API_KEY".to_string()],
            category: "Fast Inference".to_string(),
            description: "Together open-weights OpenAI-compatible API".to_string(),
        },
        ProviderPreset {
            id: "fireworks".to_string(),
            label: "Fireworks AI".to_string(),
            default_url: "https://api.fireworks.ai/inference/v1".to_string(),
            protocol: RemoteProtocol::OpenAi,
            env_keys: vec!["FIREWORKS_API_KEY".to_string()],
            category: "Fast Inference".to_string(),
            description: "Fireworks OpenAI-compatible inference API".to_string(),
        },
        ProviderPreset {
            id: "cerebras".to_string(),
            label: "Cerebras".to_string(),
            default_url: "https://api.cerebras.ai/v1".to_string(),
            protocol: RemoteProtocol::OpenAi,
            env_keys: vec!["CEREBRAS_API_KEY".to_string()],
            category: "Fast Inference".to_string(),
            description: "Cerebras wafer-scale OpenAI-compatible API".to_string(),
        },
        ProviderPreset {
            id: "litellm".to_string(),
            label: "LiteLLM Proxy".to_string(),
            default_url: "http://127.0.0.1:4000/v1".to_string(),
            protocol: RemoteProtocol::OpenAi,
            env_keys: vec!["LITELLM_API_KEY".to_string()],
            category: "Gateway".to_string(),
            description: "Local LiteLLM proxy. For Bifrost use a custom endpoint at http://127.0.0.1:8080/openai with its own virtual key.".to_string(),
        },
    ]
}

/// Builds copy-ready SDK connection snippets targeting the given Murmur base URL.
pub fn default_sdk_snippets(gateway_base_url: &str) -> Vec<SdkConnectSnippet> {
    let base = gateway_base_url.trim_end_matches('/');
    vec![
        SdkConnectSnippet {
            name: "Any OpenTelemetry / OpenInference SDK (Multi-Hop Trees)".to_string(),
            protocol: "POST /v1/traces (OTLP JSON & Protobuf)".to_string(),
            env_hint: format!(
                "OTEL_EXPORTER_OTLP_TRACES_ENDPOINT={base}/v1/traces PHOENIX_COLLECTOR_ENDPOINT={base}"
            ),
        },
        SdkConnectSnippet {
            name: "Any OpenAI-Compatible SDK".to_string(),
            protocol: "POST /v1/chat/completions & /v1/responses".to_string(),
            env_hint: format!("OPENAI_BASE_URL={base}/v1 OPENAI_API_KEY=local"),
        },
        SdkConnectSnippet {
            name: "Any Anthropic Messages SDK".to_string(),
            protocol: "POST /v1/messages".to_string(),
            env_hint: format!("ANTHROPIC_BASE_URL={base} ANTHROPIC_API_KEY=local"),
        },
        SdkConnectSnippet {
            name: "Any Google GenAI SDK".to_string(),
            protocol: "POST /v1beta/models/{model}:generateContent".to_string(),
            env_hint: format!("http_options={{\"base_url\": \"{base}\"}}"),
        },
        SdkConnectSnippet {
            name: "Any MCP Client / Custom Orchestrator".to_string(),
            protocol: "Streamable HTTP /mcp & POST /api/v1/swarm/events".to_string(),
            env_hint: format!("{base}/mcp"),
        },
    ]
}

/// Builds turnkey recipes for connecting any major AI orchestrator to Murmur via MCP,
/// protocol gateway, or lifecycle hooks.
pub fn default_orchestrator_presets(gateway_base_url: &str) -> Vec<OrchestratorPreset> {
    let base = gateway_base_url.trim_end_matches('/');
    let mcp = format!("{base}/mcp");
    vec![
        OrchestratorPreset {
            id: "antigravity".to_string(),
            label: "Antigravity".to_string(),
            brand: "antigravity".to_string(),
            category: "Agent IDE / CLI".to_string(),
            summary: "MCP fleet delegation + live Core, tool sparks & subagent hooks".to_string(),
            mcp_url: mcp.clone(),
            hook_url: Some(format!("{base}/api/v1/hooks/antigravity")),
            snippet_title: "~/.gemini/config/mcp_config.json".to_string(),
            snippet: format!(r#"{{"mcpServers": {{"murmur": {{"url": "{mcp}"}}}}}}"#),
            auto_config_target: Some("antigravity".to_string()),
            config_path_hint: Some("~/.gemini/config/mcp_config.json + hooks.json".to_string()),
        },
        OrchestratorPreset {
            id: "claude-code".to_string(),
            label: "Claude Code".to_string(),
            brand: "anthropic".to_string(),
            category: "Coding Agent".to_string(),
            summary: "Route /v1/messages + MCP delegation + live subagent lifecycle hooks"
                .to_string(),
            mcp_url: mcp.clone(),
            hook_url: Some(format!("{base}/api/v1/hooks/claude-code")),
            snippet_title: "CLI & Shell Env".to_string(),
            snippet: format!(
                "claude mcp add --transport http murmur {mcp}\nANTHROPIC_BASE_URL={base} ANTHROPIC_API_KEY=murmur claude"
            ),
            auto_config_target: Some("claude-code".to_string()),
            config_path_hint: Some("~/.claude/settings.json".to_string()),
        },
        OrchestratorPreset {
            id: "claude-desktop".to_string(),
            label: "Claude Desktop".to_string(),
            brand: "anthropic".to_string(),
            category: "Desktop App".to_string(),
            summary: "Let Claude Desktop orchestrate all local GPUs & cloud endpoints via MCP"
                .to_string(),
            mcp_url: mcp.clone(),
            hook_url: None,
            snippet_title: "claude_desktop_config.json".to_string(),
            snippet: format!(r#"{{"mcpServers": {{"murmur": {{"url": "{mcp}"}}}}}}"#),
            auto_config_target: Some("claude-desktop".to_string()),
            config_path_hint: Some("~/.config/Claude/claude_desktop_config.json".to_string()),
        },
        OrchestratorPreset {
            id: "codex".to_string(),
            label: "ChatGPT / Codex CLI".to_string(),
            brand: "openai".to_string(),
            category: "Coding Agent".to_string(),
            summary: "OpenAI Responses + Chat Completions gateway & MCP server".to_string(),
            mcp_url: mcp.clone(),
            hook_url: Some(format!("{base}/api/v1/hooks/generic")),
            snippet_title: "Shell Env".to_string(),
            snippet: format!("OPENAI_BASE_URL={base}/v1 OPENAI_API_KEY=murmur codex"),
            auto_config_target: None,
            config_path_hint: None,
        },
        OrchestratorPreset {
            id: "cursor".to_string(),
            label: "Cursor".to_string(),
            brand: "openai".to_string(),
            category: "Agent IDE".to_string(),
            summary: "Add Murmur MCP server so Cursor delegates across your whole fleet"
                .to_string(),
            mcp_url: mcp.clone(),
            hook_url: None,
            snippet_title: "~/.cursor/mcp.json".to_string(),
            snippet: format!(r#"{{"mcpServers": {{"murmur": {{"url": "{mcp}"}}}}}}"#),
            auto_config_target: Some("cursor".to_string()),
            config_path_hint: Some("~/.cursor/mcp.json".to_string()),
        },
        OrchestratorPreset {
            id: "gemini-cli".to_string(),
            label: "Gemini CLI".to_string(),
            brand: "gemini".to_string(),
            category: "Coding Agent".to_string(),
            summary: "Native Gemini bridge + MCP delegation server".to_string(),
            mcp_url: mcp.clone(),
            hook_url: Some(format!("{base}/api/v1/hooks/generic")),
            snippet_title: "~/.gemini/settings.json".to_string(),
            snippet: format!(r#"{{"mcpServers": {{"murmur": {{"httpUrl": "{mcp}"}}}}}}"#),
            auto_config_target: Some("gemini-cli".to_string()),
            config_path_hint: Some("~/.gemini/settings.json".to_string()),
        },
        OrchestratorPreset {
            id: "kimi".to_string(),
            label: "Kimi / OpenAI SDK".to_string(),
            brand: "kimi".to_string(),
            category: "SDK / Custom Agent".to_string(),
            summary: "Point Kimi, DSPy, LangGraph, or any OpenAI SDK agent at Murmur".to_string(),
            mcp_url: mcp.clone(),
            hook_url: Some(format!("{base}/api/v1/hooks/generic")),
            snippet_title: "Environment Variables".to_string(),
            snippet: format!(
                "OPENAI_BASE_URL={base}/v1 OPENAI_API_KEY=murmur PHOENIX_COLLECTOR_ENDPOINT={base}"
            ),
            auto_config_target: None,
            config_path_hint: None,
        },
        OrchestratorPreset {
            id: "custom".to_string(),
            label: "Custom / Webhook / OTLP".to_string(),
            brand: "generic".to_string(),
            category: "Protocol".to_string(),
            summary: "Any script or orchestrator via /mcp, /api/v1/hooks/generic, or /v1/traces"
                .to_string(),
            mcp_url: mcp,
            hook_url: Some(format!("{base}/api/v1/hooks/generic")),
            snippet_title: "Emit Live Pulse".to_string(),
            snippet: format!(
                r#"curl -X POST {base}/api/v1/hooks/generic -H 'Content-Type: application/json' -d '{{"orchestrator":"MyAgent","event":"pulse","goal":"Ship feature"}}'"#
            ),
            auto_config_target: None,
            config_path_hint: None,
        },
    ]
}

/// Evaluates all built-in provider presets against `config` without ever returning secret values.
pub fn evaluate_provider_statuses(config: &AppConfig, gateway_base_url: &str) -> ProvidersResponse {
    let effective_nodes = config.effective_remote_nodes();
    let providers = default_provider_presets()
        .into_iter()
        .map(|preset| {
            // The daemon resolves ADC through gcloud, independently of environment secrets.
            let (detected_env_key, key_source) = preset
                .env_keys
                .iter()
                .filter(|key| key.as_str() != GCLOUD_ADC_ENV_MARKER)
                .find_map(|key| {
                    config.resolve_env_secret_source(key)
                        .map(|source| (key.clone(), source.to_owned()))
                })
                .unzip();
            let key_detected = detected_env_key.is_some();
            let configured = effective_nodes.iter().any(|rn| {
                let base = rn.api_base_url();
                rn.name.eq_ignore_ascii_case(&preset.id)
                    || base.eq_ignore_ascii_case(preset.default_url.trim_end_matches("/v1").trim_end_matches('/'))
                    // Existing endpoints keep the address their owner configured.
                    || (preset.id == "together" && base.eq_ignore_ascii_case("https://api.together.xyz"))
            });
            ProviderStatusEntry {
                preset,
                detected_env_key,
                key_detected,
                key_source,
                configured,
            }
        })
        .collect();

    ProvidersResponse {
        gateway_base_url: gateway_base_url.trim_end_matches('/').to_string(),
        providers,
        sdk_snippets: default_sdk_snippets(gateway_base_url),
        orchestrators: default_orchestrator_presets(gateway_base_url),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn provider_chat_and_discovery_preserve_api_roots() {
        use crate::config::RemoteNode;
        let mut ids = std::collections::HashSet::new();
        for preset in default_provider_presets() {
            assert!(ids.insert(preset.id.clone()), "duplicate preset {}", preset.id);
            let node = RemoteNode {
                name: preset.id.clone(),
                url: format!("{}/", preset.default_url),
                ephemeral: false,
                api_key_env: preset.env_keys.first().cloned(),
                protocol: preset.protocol,
            };
            assert_eq!(node.effective_protocol(), preset.protocol, "{}", preset.id);
            if preset.id == "anthropic" {
                assert_eq!(node.effective_protocol(), RemoteProtocol::Anthropic);
                assert_eq!(format!("{}/v1/messages", node.api_base_url()), "https://api.anthropic.com/v1/messages");
            } else {
                assert_eq!(node.effective_protocol(), RemoteProtocol::OpenAi, "{}", preset.id);
                for path in ["models", "chat/completions"] {
                    assert_eq!(
                        node.openai_endpoint_url(path),
                        format!("{}/{path}", preset.default_url),
                        "unexpected endpoint for {}", preset.id
                    );
                }
            }
        }
    }

    #[test]
    fn presets_keep_keys_and_gateway_defaults_distinct() {
        let presets = default_provider_presets();
        let preset = |id: &str| presets.iter().find(|p| p.id == id).unwrap();
        assert_eq!(preset("poe").env_keys, ["POE_API_KEY"]);
        assert_eq!(preset("poe").default_url, "https://api.poe.com/v1");
        assert_eq!(preset("kimi").env_keys, ["KIMI_API_KEY"]);
        assert_eq!(preset("moonshot").env_keys, ["MOONSHOT_API_KEY"]);
        assert_eq!(preset("litellm").default_url, "http://127.0.0.1:4000/v1");
        assert_eq!(preset("litellm").env_keys, ["LITELLM_API_KEY"]);
        assert_eq!(preset("vertex").env_keys, [GCLOUD_ADC_ENV_MARKER]);
    }

    #[test]
    fn existing_together_endpoint_is_recognized_and_adc_is_not_a_key() {
        use crate::config::{RemoteNode, StorageConfig};
        let dir = tempfile::tempdir().unwrap();
        let secrets_env_path = dir.path().join("test.env");
        fs::write(&secrets_env_path, "GCLOUD_ADC=placeholder\n").unwrap();
        let cfg = AppConfig {
            secrets_env_path,
            storage: StorageConfig {
                dynamic_nodes_path: dir.path().join("nodes.json"),
                ..Default::default()
            },
            remote_nodes: vec![RemoteNode {
                name: "saved-provider".into(),
                url: "https://api.together.xyz/v1/".into(),
                ephemeral: false,
                api_key_env: None,
                protocol: RemoteProtocol::OpenAi,
            }],
            ..Default::default()
        };
        let resp = evaluate_provider_statuses(&cfg, "http://localhost");
        let together = resp.providers.iter().find(|p| p.preset.id == "together").unwrap();
        assert!(together.configured);
        assert_eq!(together.preset.default_url, "https://api.together.ai/v1");
        assert_eq!(cfg.remote_nodes[0].url, "https://api.together.xyz/v1/");
        let vertex = resp.providers.iter().find(|p| p.preset.id == "vertex").unwrap();
        assert!(!vertex.key_detected);
        assert_eq!(vertex.detected_env_key, None);
        assert_eq!(vertex.key_source, None);
    }

    #[test]
    fn provider_presets_detect_env_keys_from_secrets_env_without_exposing_values() {
        let dir = tempfile::tempdir().expect("tmp");
        let env_file = dir.path().join("secrets.env");
        fs::write(
            &env_file,
            "KIMI_API_KEY=dummy-kimi-token-value\nGOOGLE_API_KEY=dummy-gem-token-value\n",
        )
        .expect("write env");

        let cfg = AppConfig {
            secrets_env_path: env_file,
            ..Default::default()
        };
        let resp = evaluate_provider_statuses(&cfg, "http://127.0.0.1:11435");
        let json = serde_json::to_string(&resp).expect("serialize");
        assert!(!json.contains("dummy-kimi-token-value"));
        assert!(!json.contains("dummy-gem-token-value"));

        let kimi = resp
            .providers
            .iter()
            .find(|p| p.preset.id == "kimi")
            .expect("kimi preset");
        assert!(kimi.key_detected);
        assert_eq!(kimi.detected_env_key.as_deref(), Some("KIMI_API_KEY"));
        assert_eq!(kimi.key_source.as_deref(), Some("secrets.env"));

        let gemini = resp
            .providers
            .iter()
            .find(|p| p.preset.id == "gemini")
            .expect("gemini preset");
        assert!(gemini.key_detected);
        assert_eq!(gemini.detected_env_key.as_deref(), Some("GOOGLE_API_KEY"));
        assert!(resp.sdk_snippets.len() >= 4);
        assert!(resp.orchestrators.len() >= 6);
    }

    #[test]
    fn coding_plan_presets_detect_env_keys_without_exposing_values() {
        let dir = tempfile::tempdir().expect("tmp");
        let env_file = dir.path().join("secrets.env");
        fs::write(
            &env_file,
            "ZHIPU_API_KEY=dummy-zhipu-secret\nMINIMAX_API_KEY=dummy-minimax-secret\n",
        )
        .expect("write env");

        let cfg = AppConfig {
            secrets_env_path: env_file,
            ..Default::default()
        };
        let resp = evaluate_provider_statuses(&cfg, "http://127.0.0.1:11435");
        let json = serde_json::to_string(&resp).expect("serialize");
        assert!(!json.contains("dummy-zhipu-secret"));
        assert!(!json.contains("dummy-minimax-secret"));

        let zhipu = resp
            .providers
            .iter()
            .find(|p| p.preset.id == "zhipu-coding")
            .expect("zhipu-coding preset");
        assert_eq!(zhipu.preset.label, "Zhipu GLM Coding Plan");
        assert_eq!(
            zhipu.preset.default_url,
            "https://open.bigmodel.cn/api/coding/paas/v4"
        );
        assert!(zhipu.key_detected);
        assert_eq!(zhipu.detected_env_key.as_deref(), Some("ZHIPU_API_KEY"));

        let minimax = resp
            .providers
            .iter()
            .find(|p| p.preset.id == "minimax-coding")
            .expect("minimax-coding preset");
        assert_eq!(minimax.preset.label, "MiniMax (M Plan or API)");
        assert_eq!(minimax.preset.default_url, "https://api.minimax.io/v1");
        assert!(minimax.key_detected);
        assert_eq!(minimax.detected_env_key.as_deref(), Some("MINIMAX_API_KEY"));

        let kimi = resp
            .providers
            .iter()
            .find(|p| p.preset.id == "kimi")
            .expect("kimi preset");
        assert_eq!(kimi.preset.label, "Kimi Code");
        assert_eq!(kimi.preset.default_url, "https://api.kimi.ai/coding/v1");
    }
}
