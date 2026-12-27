# Vendor connections in Swarm Chat

Reviewed December 27, 2026. The catalog has 23 entries. Two use OpenCode. An installed executable tells Murmur what it can launch. The adapter's response to initialization determines the commands and session operations available at runtime.

## What works in each view

- **Activity** uses [native hooks or generic events](hooks.md). A node with tool activity can appear even when the vendor offers no chat connection. Each native subagent has a direct wire from its orchestrator unless the event identifies a parent worker.
- **Live** uses the vendor's own process or API. Codex supports reading and sending to an open thread through the shared local app server. The active turn must match before steering. Claude Code and OpenCode currently expose project-scoped discovery in Murmur. OpenCode requires an existing loopback server with the [current session API](https://opencode.ai/docs/openapi.json) and lists running top-level sessions. The older v1 server is unsupported for live discovery. If `MURMUR_OPENCODE_ADDR` is configured, OpenCode and Poe resume only after the server confirms the selected ID is absent from its running sessions. A failed status check leaves the chat closed in Murmur.
- **New / Saved** starts a separate ACP adapter. Resume only a conversation that has closed in its original client. The [session list protocol](https://agentclientprotocol.com/protocol/session-list) supports filtering by folder and pagination. Murmur follows up to 32 pages and 4096 records, checks canonical project paths, and rejects conflicting locations and repeated cursors. When listing is available, it checks the requested ID again before loading. For adapters supporting load alone, the vendor enforces folder scope on an explicit load.
- **Slash commands** come from the [adapter's session updates](https://agentclientprotocol.com/protocol/slash-commands). Run terminal-only commands in their original client. Murmur keeps the draft.

## Working in a chat

Drag across a message to select text. Double-click a word or press Ctrl+A with a message selected to select the whole message. Ctrl+C copies the selection as displayed. **Copy** copies the original Markdown. In the composer use Ctrl+V, or **Paste** in the native app, to replace a selection or insert at the caret. Ctrl+Z undoes the paste. Use Command on macOS. Enter sends and Shift+Enter inserts a line break.

For a live Codex thread, **Send** steers an active turn or submits to the vendor queue when idle. **Queue** explicitly waits. The visible chat refreshes more frequently during a reply. A linked Git checkout used by a local MCP worker stays under the initiating chat when Murmur can verify the session or uniquely identify the active parent project. The worker still runs in its requested directory.

For an existing Antigravity CLI conversation, open the project node and select **Chat**. Murmur checks the default profile's ACP session list for that exact folder and checks the local CLI presence lock. While the terminal holds the chat, reply there or use [Agent View](https://antigravity.google/docs/cli/agent-view/) on a shared server. After closing the original session, **Continue here** requests the same saved ID through ACP. For a chat you can type into directly from the start, use **New / Saved → Antigravity**.

The live Antigravity viewer reads recent completed messages from the CLI's local transcript on this machine. It shows up to 64 messages from the last MiB, with up to 8192 characters per message. The CLI's local transcript and lock formats may change. If unavailable, use the original client. Profile-specific saved chats remain available through **New / Saved** when the vendor supports them.

## Primary adapters

| Adapter | Launch and setup | Evidence |
| --- | --- | --- |
| Codex | [codex-acp](https://github.com/agentclientprotocol/codex-acp) for ACP. Use a shared [Codex app server](https://developers.openai.com/codex/app-server/) for Live. | ACP project listing and live read verified locally. Steering and stale-turn rejection tested with two isolated clients and a mock model. |
| Antigravity | [agy acp](https://antigravity.google/docs/cli/reference/). Use [Agent View](https://antigravity.google/docs/cli/agent-view/) for an existing server conversation. | ACP initialization and project listing verified locally. Live viewing requires the local default profile and a compatible CLI transcript. |
| Claude Code | Murmur uses [claude-agent-acp](https://github.com/agentclientprotocol/claude-agent-acp) and an installed [Claude CLI](https://code.claude.com/docs/en/cli-reference). | Fixture tests cover discovery, including duplicate processes and project boundaries. No account-backed test in this audit. |
| Cursor | [cursor-agent acp](https://cursor.com/docs/cli/acp) | Launch checked against the [registry](https://cdn.agentclientprotocol.com/registry/v1/latest/registry.json). |
| Gemini CLI | [gemini --acp](https://geminicli.com/docs/cli/acp-mode/) | Vendor command reference. |
| Kimi Code | [kimi acp](https://moonshotai.github.io/kimi-cli/en/reference/kimi-command.html) | Vendor reference and registry. A Kimi model in the fleet is separate from the local Kimi adapter. |

## Secondary ACP adapters

Compared with the [ACP Registry manifest](https://cdn.agentclientprotocol.com/registry/v1/latest/registry.json), the [ACP agent directory](https://agentclientprotocol.com/get-started/agents) and linked maintainers’ guides. Confidence describes the evidence for the launch instructions. These checks do not establish local installation, authentication or live attachment.

| Adapter | Launch and setup evidence | Confidence |
| --- | --- | --- |
| Factory Droid | The [registry](https://cdn.agentclientprotocol.com/registry/v1/latest/registry.json) specifies `droid exec --output-format acp-daemon` for `droid@1.42.0`. Older installations may expose different flags. | High |
| Amp | Install and sign in to Amp first, then use the [community adapter’s binary release](https://github.com/tao12345666333/amp-acp) as `amp-acp`. The registry uses a binary. Use a release matching the host platform. | High |
| Roo Code | [Roo announced its shutdown](https://github.com/RooCodeInc/Roo-Code-Docs/blob/main/docs/sunset.md) for May 15, 2026. No maintained `roo-acp` launch was verified. | Low for launch |
| Aider | The [community bridge](https://github.com/jorgejhms/aider-acp) requires Aider and a built JS entry point. Use Custom ACP with `node /absolute/path/to/aider-acp/dist/index.js`. A standalone `aider-acp` command was unverified. | Medium |
| MiniMax | [MiniMax Code](https://github.com/MiniMax-AI/minimax-code) supports `mcode acp` from `@minimax-ai/code`. Its registry launcher is `@minimax-ai/code-acp`. Check the executable’s identity because [Minion Code](https://github.com/femto/minion-code) also uses `mcode`. | High |
| DeepSeek | [Community bridge](https://github.com/xintaofei/deepseek-acp) documents `deepseek-acp` from npm. The [vendor’s DSH adapter](https://github.com/deepseek-ai/deepseek-harness/blob/master/packages/acp/README.md) is a separate implementation. | High |
| GLM | The [community GLM agent](https://github.com/stefandevo/glm-acp-agent) uses the npm package and executable `glm-acp-agent`. | High |
| Qwen Code | [Qwen](https://qwenlm.github.io/qwen-code-docs/en/users/integration-zed/) and the registry use `qwen --acp` from `@qwen-code/qwen-code`. | High |
| Grok | [Grok Build](https://docs.grok.com/build/cli/headless-scripting) uses `grok agent stdio` from `@xai-official/grok`. | High |
| Mistral Vibe | The [Vibe CLI](https://docs.mistral.ai/vibe/code/use-vibe-in-other-ides) supplies `vibe-acp`. | High |
| OpenCode | [OpenCode](https://opencode.ai/docs/cli/acp/) uses `opencode acp`. | High |
| Poe | Use `opencode acp` after signing in. [Poe](https://poe.com/api/applications/OpenCode) recommends running `/connect` in OpenCode and choosing Poe. Executable detection alone cannot verify the provider. | High |
| Hermes | [Hermes](https://hermesagent.com/docs/user-guide/features/acp) documents `hermes acp` and the setup check `hermes acp --check`. The dependency check and ACP project listing passed locally. | High |
| Goose | The [registry](https://cdn.agentclientprotocol.com/registry/v1/latest/registry.json) launches the [Goose CLI](https://github.com/block/goose) with `goose acp`. | High |
| Cline | The [registry](https://cdn.agentclientprotocol.com/registry/v1/latest/registry.json) specifies `cline --acp` for npm package `cline@3.0.77`. | High |
| Auggie | [Augment](https://docs.augmentcode.com/cli/acp/agent) uses `auggie --acp` from `@augmentcode/auggie`. | High |
| Kiro | [Kiro CLI](https://kiro.dev/docs/cli/acp/) uses `kiro-cli acp`. | High |

## Reproducing the checks

With an installed, signed-in adapter, choose an empty project folder containing spaces and check **Saved**. An empty list is expected. Switch to a project with saved sessions and confirm only conversations for that project are offered. A successful list does not establish permission to send a message or resume a chat. A clean profile may require sign-in or omit a managed runtime.

The following test suites use mock clients, temporary directories and loopback servers. The separate real Claude test uses an account and remains ignored by default.

```sh
cargo test --locked -p murmur-daemon --lib agents::
cargo test --locked -p murmur-gui --lib tabs::swarm::
cargo test --locked -p murmur-gui --test headless_render -- --test-threads=1
```

When investigating a missing connection, record the adapter version, capability names, failing operation and error code. Omit prompts, access tokens, chat titles and raw server responses.
