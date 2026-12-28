# Provider preset compatibility

Reviewed 28 December 2026 against the linked vendor references. This covers the 19 entries in `default_provider_presets`. The variable names below are Murmur's lookup order. Vendors generally accept a key in an HTTP header regardless of the local variable name. The URLs and aliases apply to new presets. Saved nodes keep their configured URLs and key references.

Unless indicated, the preset sends OpenAI-compatible Chat Completions requests to the listed root plus `/chat/completions`. A custom API root already includes its version or gateway prefix.

| Preset and upstream reference | Base URL | Murmur authentication and scope |
| --- | --- | --- |
| [Kimi Code](https://www.kimi.com/code/docs/en/) | `https://api.kimi.ai/coding/v1` | `KIMI_API_KEY` for international coding membership |
| [Zhipu GLM Coding Plan](https://docs.bigmodel.cn/cn/coding-plan/tool/others) | `https://open.bigmodel.cn/api/coding/paas/v4` | `ZHIPU_API_KEY` is Murmur's local name for a mainland plan key. [Zhipu's SDK example](https://docs.bigmodel.cn/cn/guide/develop/openai/introduction) uses `ZAI_API_KEY`, also used by the [international service](https://docs.z.ai/api-reference/introduction). Choose the matching host explicitly. |
| [MiniMax](https://platform.minimax.io/docs/api-reference/text-openai-api) | `https://api.minimax.io/v1` | `MINIMAX_API_KEY`. The [kind of key](https://platform.minimax.io/docs/m-plan/faq) determines M Plan quota or pay-as-you-go billing. |
| [Moonshot / Kimi API](https://platform.kimi.ai/docs/get-your-api-key) | `https://api.moonshot.ai/v1` | `MOONSHOT_API_KEY` for international API billing. Auto-detection no longer reuses a Kimi Code key. |
| [Google Gemini](https://ai.google.dev/gemini-api/docs/openai) | `https://generativelanguage.googleapis.com/v1beta/openai` | `GEMINI_API_KEY`, then `GOOGLE_API_KEY`. The [Google SDK](https://ai.google.dev/gemini-api/docs/api-key) reverses that precedence when both exist. |
| [Google Vertex AI](https://docs.cloud.google.com/vertex-ai/generative-ai/docs/samples/generativeaionvertexai-gemini-chat-completions-function-calling-config) | `https://us-central1-aiplatform.googleapis.com/v1beta1/projects/PROJECT_ID/locations/us-central1/endpoints/openapi` | Choose a project and region. `GCLOUD_ADC` tells the daemon to request an access token through gcloud. A variable named `GCLOUD_ADC` supplies no API key. |
| [Colab GPU with a forwarded vLLM server](https://docs.vllm.ai/en/stable/serving/online_serving/openai_compatible_server/) | `http://127.0.0.1:8000/v1` | Local example. Set the endpoint and optional server key for the notebook's actual forwarding setup. |
| [Anthropic Claude](https://platform.claude.com/docs/en/manage-claude/api-keys) | `https://api.anthropic.com` | `ANTHROPIC_API_KEY`. Uses native Messages at `/v1/messages`. |
| [OpenAI](https://developers.openai.com/api/reference/resources/chat/subresources/completions/methods/create) | `https://api.openai.com/v1` | [`OPENAI_API_KEY`](https://developers.openai.com/api/reference/overview) |
| [OpenRouter](https://openrouter.ai/docs/guides/features/compatibility) | `https://openrouter.ai/api/v1` | `OPENROUTER_API_KEY` |
| [Nous Portal](https://portal.nousresearch.com/compare) | `https://inference-api.nousresearch.com/v1` | [`NOUS_API_KEY`](https://github.com/NousResearch/hermes-agent/blob/main/plugins/model-providers/nous/__init__.py) |
| [DeepSeek](https://api-docs.deepseek.com/) | `https://api.deepseek.com/v1` | `DEEPSEEK_API_KEY`. Preserves the [versioned base in DeepSeek's client example](https://github.com/deepseek-ai/DeepSeek-V2/blob/main/README.md). The current quickstart uses the unversioned root. |
| [Groq](https://console.groq.com/docs/openai) | `https://api.groq.com/openai/v1` | `GROQ_API_KEY` |
| [xAI / Grok](https://docs.grok.com/developers/model-capabilities/legacy/chat-completions) | `https://api.x.ai/v1` | `XAI_API_KEY`. The [vendor lists both domains](https://docs.grok.com/developers/advanced-api-usage/mtls), including `api.grok.com`. |
| [Mistral](https://docs.mistral.ai/getting-started/quickstarts/studio/activate-and-generate-api-key/) | `https://api.mistral.ai/v1` | `MISTRAL_API_KEY` |
| [Together AI](https://docs.together.ai/docs/inference/openai-compatibility) | `https://api.together.ai/v1` | `TOGETHER_API_KEY`. Saved `api.together.xyz` endpoints still count as configured. |
| [Fireworks AI](https://docs.fireworks.ai/tools-sdks/openai-compatibility) | `https://api.fireworks.ai/inference/v1` | `FIREWORKS_API_KEY` |
| [Cerebras](https://inference-docs.cerebras.ai/quickstart) | `https://api.cerebras.ai/v1` | `CEREBRAS_API_KEY` |
| [LiteLLM Proxy](https://docs.litellm.ai/docs/proxy/user_keys) | `http://127.0.0.1:4000/v1` | `LITELLM_API_KEY`. For [Bifrost](https://docs.getbifrost.ai/integrations/openai-sdk/overview), use a custom endpoint such as `http://127.0.0.1:8080/openai` and that gateway's virtual key. |

## Verification limits

The preset tests exercise local URL construction, credential selection and saved endpoint recognition. They use no vendor sessions or inference calls. They cannot confirm account entitlements, regional availability, model names, discovery support at each vendor's `/models` path, or whether a gateway implements optional streaming, tool or Responses features. The Colab and LiteLLM addresses assume a running local service.
