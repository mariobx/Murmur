# Installed agent compatibility review

December 28, 2026. This supplements [Swarm Chat setup](vendor-compatibility.md). The comparison covers every built-in entry in `agents/harnesses.rs`, using the [ACP registry manifest](https://cdn.agentclientprotocol.com/registry/v1/latest/registry.json) and the sources below. “Confirmed” refers to the launch contract. The review used synthetic streams and executable fixtures. It did not sign into vendor accounts, send prompts to them or verify their model entitlements.

| Adapter | Murmur command | Evidence and limits |
| --- | --- | --- |
| Codex | `codex-acp` | Confirmed by the [adapter project](https://github.com/agentclientprotocol/codex-acp). The default package includes Codex. A minimal installation requires its own `CODEX_PATH`. |
| Gemini CLI | `gemini --acp` | Confirmed by [Gemini CLI](https://geminicli.com/docs/cli/acp-mode/). |
| Antigravity | `agy acp` | Confirmed by [Google](https://antigravity.google/docs/ide/extensions/acp/). The registry's bundled launcher uses a separate process per session. Murmur uses the installed CLI's default mode. |
| Cursor | `cursor-agent acp` | Confirmed by the registry's Cursor entry. The desktop editor command alone is insufficient. |
| Kimi Code | `kimi acp` | Confirmed by [Moonshot](https://moonshotai.github.io/kimi-cli/en/reference/kimi-command.html) and both Kimi registry entries. |
| DeepSeek | `deepseek-acp` | Confirmed by the [community package manifest](https://github.com/xintaofei/deepseek-acp/blob/main/package.json). The [DeepSeek Harness adapter](https://github.com/deepseek-ai/deepseek-harness/blob/master/packages/acp/README.md) is separate. |
| MiniMax | `mcode acp` | Confirmed by [MiniMax Code](https://github.com/MiniMax-AI/minimax-code). The registry also offers a distinct npm launcher. The executable name alone does not establish its publisher. |
| Qwen Code | `qwen --acp` | Confirmed by [Qwen's Zed integration](https://qwenlm.github.io/qwen-code-docs/en/users/integration-zed/) and the registry. |
| GLM | `glm-acp-agent` | Confirmed by the registry for the [community Coding Plan adapter](https://github.com/stefandevo/glm-acp-agent). |
| Grok | `grok agent stdio` | Confirmed by the [CLI guide](https://docs.grok.com/build/cli/headless-scripting). |
| Mistral Vibe | `vibe-acp` | Confirmed by [Mistral](https://docs.mistral.ai/vibe/code/use-vibe-in-other-ides). |
| OpenCode | `opencode acp` | Confirmed by [OpenCode](https://opencode.ai/docs/cli/acp/). |
| Poe | `opencode acp` | Confirmed through [Poe's OpenCode integration](https://poe.com/api/applications/OpenCode). Sign in through OpenCode and select Poe. Murmur restricts the provider list to Poe. |
| Hermes | `hermes acp` | Confirmed by [Hermes](https://hermesagent.com/docs/user-guide/features/acp). The optional ACP dependencies must be installed. |
| Goose | `goose acp` | Confirmed by the registry's [Goose](https://github.com/block/goose) entry. |
| Aider | `aider-acp` | Standalone executable unverified. The [community bridge](https://github.com/jorgejhms/aider-acp) documents a built JavaScript entry point that can run through Custom ACP. |
| Cline | `cline --acp` | Confirmed by the registry's [Cline](https://github.com/cline/cline) entry. |
| Roo Code | `roo-acp` | Legacy entry, unverified. See [Roo's shutdown notice](https://github.com/RooCodeInc/Roo-Code-Docs/blob/main/docs/sunset.md). |
| Amp | `amp-acp` | Confirmed by the registry for this [community bridge](https://github.com/tao12345666333/amp-acp). |
| Factory Droid | `droid exec --output-format acp-daemon` | Confirmed by the registry's Factory Droid entry. |
| Auggie | `auggie --acp` | Confirmed by [Augment](https://docs.augmentcode.com/cli/acp/agent). |
| Kiro | `kiro-cli acp` | Confirmed by [Kiro](https://kiro.dev/docs/cli/acp/). |
| Claude Code | `claude-agent-acp` | Confirmed by the [adapter project](https://github.com/agentclientprotocol/claude-agent-acp). Murmur supplies the installed CLI path through `CLAUDE_CODE_EXECUTABLE`. |

## One-shot CLI workers

- **Codex** uses [JSON Lines output](https://developers.openai.com/codex/noninteractive/) and requires a completed turn. The probe reads the top-level model in the [user configuration](https://developers.openai.com/codex/config-basic/) under [CODEX_HOME](https://developers.openai.com/codex/config-advanced/). Project and profile overrides can change the effective model.
- **Claude Code** uses [print mode with streaming JSON](https://code.claude.com/docs/en/headless). The result must indicate success and the parent worker must supply its own answer. Forwarded subagent messages carry a [parent tool ID](https://code.claude.com/docs/en/cli-reference) and stay out of the parent answer. The settings directory follows [CLAUDE_CONFIG_DIR](https://code.claude.com/docs/en/env-vars).
- **Antigravity** uses [headless print flags](https://antigravity.google/docs/cli/reference/) with an embedded server and structured output. A completed successful result supplies the answer. The host determines sandbox availability.

Executable discovery only establishes that a launch candidate exists. A local sign-in file can be stale, and an OS keyring may be in use without such a file. The probe cannot infer the subscription tier. ACP session capabilities and the selected account's actual model list remain runtime checks.
