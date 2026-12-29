<p align="center">
  <img src="assets/murmur-logo.png" alt="Murmur Logo" width="144" height="144" />
</p>

<h1 align="center">Murmur</h1>

<p align="center">
  <strong>Model-Agnostic AI Swarm Control Plane, Multi-Protocol Gateway, MCP Delegation Server &amp; Apple Dark Liquid Glass Visualizer</strong>
</p>

<p align="center">
  Connect <em>any</em> orchestrator (Antigravity, Claude Code, Claude Desktop, ChatGPT/Codex, Cursor, Gemini CLI, Kimi, or custom scripts) to <em>any</em> local GPU engine or cloud BYOK endpoint — and watch every live route, thought, subagent delegation, and hardware metric stream at 60 fps.
</p>

---

## Highlights

- **Zero-Config Local Engine Discovery (8 Runtimes):** Auto-probes **Ollama**, **LM Studio**, **llama.cpp Server**, **vLLM**, **SGLang**, **MLX LM Server**, **Unsloth Studio**, and **Strata Engine** on localhost, surfacing online models immediately and offering 1-click official install links for runtimes you have not installed yet.
- **Cloud provider presets, Google Cloud and Colab Companion:** Built-in presets for **Nous Research**, **OpenRouter**, **[Poe API](docs/project-accounts.md#connect-poe-or-anthropic-directly)**, **Kimi**, **Moonshot**, **Zhipu Coding**, **MiniMax Coding**, **Anthropic Claude**, **Google Gemini**, **Google Vertex AI** (`gcloud` ADC OAuth2 — zero static API keys), **Google Colab GPU** (headless [`contrib/colab_launch.py`](contrib/colab_launch.py) via official `google-colab-cli` + native SSH port-forwarding, plus 1-click [`contrib/colab-serve.ipynb`](contrib/colab-serve.ipynb) notebook with curated 2026 coding models), **OpenAI**, **DeepSeek**, **Groq**, **xAI**, **Mistral**, **Together**, **Fireworks**, **Cerebras**, and **LiteLLM**, plus a **"+ Custom Endpoint"** form for any OpenAI-, Anthropic-, or Gemini-compatible URL.
- **Multi-Protocol Translation Gateway (`:11435`):**
  - OpenAI Chat Completions (`/v1/chat/completions`) and Responses API (`/v1/responses`)
  - Native Anthropic Messages API (`/v1/messages`)
  - Native Google Gemini API (`/v1beta/models/{model}:generateContent` & `:streamGenerateContent`)
  - Route explicitly via `<node>/<model>` (e.g. `nous/Hermes-4-70B`, `kimi/kimi-k2.5`, `gpu-box/gemma-4-26b`) or seamlessly across local runtimes.
  - For file jobs (`orchestrate_file`), name only the model (e.g. `qwen2.5-coder:7b`) to let the job move to another machine that has it when one stops answering. `<node>/<model>` always stays on that machine.
- **Built-In Streamable HTTP MCP Server (`/mcp`):** Exposes `list_fleet`, `delegate`, `delegate_parallel`, and `report_status` over JSON-RPC 2.0 so any MCP-compatible client can discover and delegate to your entire fleet out of the box.
- **Agent Lifecycle Hooks (`/api/v1/hooks/{antigravity,claude-code,generic}`):** Fail-open telemetry receivers let cloud-hosted orchestrators and subagents bloom live on the Swarm canvas even when they do not proxy inference through localhost.
- **Elastic Multi-Project Swarm Visualizer with Official Full-Color Brand Logos:**
  - Canonical `(Harness, Workspace)` Core identity automatically separates concurrent tabs across different projects (e.g. `Antigravity · Local-AI-Dash` vs `Antigravity · FuzzerLLM`), merges same-project chats into a single Core with a live `N chats` badge, and renders **ONE shared Endpoint Pod** with dual color-coded wires whenever multiple projects hit the same GPU simultaneously.
  - Draggable Orchestrator Cores, Pods, and Petals; 1-click **Focus Core** filtering; ballistic **flint-and-steel command sparks** tethered directly to the owning Core/Pod rim; and 22 bundled offline full-color dark-mode vendor/engine brand icons.
  - Causal lineage tracking promotes delegating endpoints into **Sub-Orchestrators** with Ring-2 branded Subagent Petals, braided throughput conduits, traveling prompt capsules, and live `<think>` / output / TTFT-vs-Decode / 1-click `Copy curl` inspectors.
  - Built-in **Quick-Timelapse Replay** over SQLite history with idle-gap compression.
- **Built-In SQLite Tracing & OTLP Ingest (`POST /v1/traces`):** Always-on local span storage with FTS5 full-text search, parent/child waterfalls, correlated GPU power/temperature/VRAM snapshots, cloud-spend-saved analytics, and JSONL/CSV export — no separate tracing server required.
- **3-Step First-Run Setup Wizard + Auto-Daemon Launch:** Running `murmur` automatically starts `murmurd` if it is not already running (and never interferes with a systemd-managed daemon), opening the Liquid Glass **Connect Your Stack** wizard on fresh installs.

---

## Quick Start

### Install the desktop app

Download a package for your computer from [Releases](https://github.com/mariobx/Murmur/releases) or the artifacts of a successful [Desktop packages run](https://github.com/mariobx/Murmur/actions/workflows/desktop.yml). Extract the GitHub artifact ZIP first.

| Platform | Open Murmur |
| --- | --- |
| Windows x64 | Run the installer, then choose **Murmur** in Start. |
| macOS on Apple Silicon or Intel | Choose the arm64 or x86_64 disk image, drag **Murmur** to Applications and open it there. |
| Linux x86_64 | Install the Debian package and use the application menu, or extract the portable archive and run `bin/murmur`. |

The app starts its bundled gateway when needed. Under **Connect**, choose which agents to connect to Murmur MCP. Under **Providers**, add the accounts or endpoints you want to use. Vendor tools and sign-in stay under your control.

These are development builds. Windows packages are unsigned and macOS builds have an ad-hoc signature without notarization. See the [desktop guide](docs/desktop.md) for verification, platform limitations and build instructions.

### 1. Build from source on Linux (Rust 1.90+)

```bash
cargo build --release --workspace
install -Dm755 target/release/murmurd ~/.local/bin/murmurd
install -Dm755 target/release/murmur  ~/.local/bin/murmur
install -Dm644 assets/murmur-logo.png ~/.local/share/icons/hicolor/256x256/apps/murmur.png
install -Dm644 contrib/murmur.desktop ~/.local/share/applications/murmur.desktop
```

### 2. Launch

```bash
murmur
```

`murmur` auto-detects whether `murmurd` is already listening on `127.0.0.1:11435`, starts it automatically if needed, and opens the **Connect Your Stack** wizard on a clean install.

### 3. Optional: Run `murmurd` as a systemd User Service

```bash
install -Dm644 contrib/murmurd.service ~/.config/systemd/user/murmurd.service
systemctl --user daemon-reload
systemctl --user enable --now murmurd.service
```

### 4. Optional: Use the App in a Browser

The same app, Swarm view included, can also run in a browser with WebGPU. It is off unless you build and enable it, and the desktop app does not need it.

```bash
rustup target add wasm32-unknown-unknown
cargo install wasm-bindgen-cli --version 0.2.130 --locked  # must match wasm-bindgen in Cargo.lock
./scripts/build-web.sh
cargo build --release -p murmur-daemon --features web-ui
```

Set `web_ui = true` in `~/.config/murmur/config.toml`, start `murmurd` and open `http://localhost:11435/app/`. Browsers only offer WebGPU on `localhost` or over HTTPS, so reach a remote daemon through a tunnel: `ssh -L 11435:127.0.0.1:11435 user@host`.

Run both build steps again after changing the GUI. In a browser the app only talks to the daemon that served it, and the paste buttons do nothing (Ctrl+V works).

### 5. Optional: Install Without the GUI

The gateway, MCP server, hooks and tracing all live in `murmurd`, which contains no GUI code. On a server, or if you only want delegation, build just that:

```bash
cargo build --release -p murmur-daemon
install -Dm755 target/release/murmurd ~/.local/bin/murmurd
murmurd
```

Step 3 keeps it running in the background. Without the setup wizard, add your GPU machines to `~/.config/murmur/config.toml` (see [Configuration](#configuration-configmurmurconfigtoml)) and point your orchestrator at `http://127.0.0.1:11435/mcp`. The `murmur` commands, such as `murmur run`, come with the GUI and are not included.

---

## Connect Any Orchestrator

| Orchestrator | Integration Path | Endpoint / Config |
| --- | --- | --- |
| **Antigravity** | Streamable HTTP MCP + Lifecycle Hooks | `http://127.0.0.1:11435/mcp` + `POST /api/v1/hooks/antigravity` |
| **Claude Code** | Anthropic Base URL + Hooks | `ANTHROPIC_BASE_URL=http://127.0.0.1:11435` + `POST /api/v1/hooks/claude-code` |
| **Claude Desktop** | MCP Bridge / Proxy | `http://127.0.0.1:11435/mcp` |
| **ChatGPT / Codex / OpenAI SDK** | OpenAI Base URL | `OPENAI_BASE_URL=http://127.0.0.1:11435/v1` |
| **Cursor** | Streamable HTTP MCP | `http://127.0.0.1:11435/mcp` |
| **Gemini CLI / Google GenAI SDK** | Gemini Base URL | `GOOGLE_GEMINI_BASE_URL=http://127.0.0.1:11435` |
| **Kimi / Moonshot / OpenAI-compat** | OpenAI Base URL | `OPENAI_BASE_URL=http://127.0.0.1:11435/v1` |
| **Custom Agents / Scripts** | Gateway + Generic Hook + OTLP | `/v1/chat/completions`, `/api/v1/hooks/generic`, `/v1/traces` |

Use the in-app **Connect** wizard (Step 3) for 1-click copy snippets or explicit **Preview & Apply (with `.murmur.bak` backup)** auto-configuration.

### Follow work in Swarm Chat

Open an agent’s **Chat** to follow its public activity. Working dots follow the selected agent’s state and pause when an answer or approval is due. Click a group of finished tool calls to expand it. Attached Codex, Claude Code and Antigravity transcripts show tool names or action types when available. A **Called** label means the vendor reported a call without its outcome.

In the desktop app, **+ Images** opens the system file picker for a live Codex thread or an ACP agent advertising image input. Select multiple PNG, JPEG or WebP files, or use **Paste** for a screenshot. Click the X on a thumbnail to remove it. Images are converted to PNG locally. A message can include up to 16 images totaling 12 MiB after conversion. The selected vendor receives the images when you send. Chat history shows their count. Drafts stay in memory and belong to the original thread. If delivery is uncertain, check the original chat before retrying.

To keep Antigravity under the current orchestrator, use Murmur’s `delegate` with `antigravity-cli/<model>`, the current orchestrator, session ID and absolute workspace. This needs an installed `agy` with `--output-format stream-json`. The default deadline is 260 seconds per Antigravity attempt. An independent CLI session has its own card.

**Reading the measurements**. A tilde beside tokens per second indicates an estimate from recent output. A private Thisbe request shows elapsed time and response chunks on the owner’s local dashboard. A non-streaming request can stay at **Awaiting reply** until it finishes. Neither the private prompt nor the response appears in Swarm.

Use `list_fleet(task_type="fix")` for historical outcomes specific to a task type. Check the run count and date alongside the pass rate. New native coding scores count checked attempts separately for each model and node. Older fallback jobs only recorded the final model. Imported results retain their reported outcomes. Saved benchmarks and recent observed throughput are separate measurements. Refreshing them does not run new benchmarks.

### Use multiple vendor logins in one project

Open **Providers → Add account → Agent login** to register profiles for Google Antigravity, Gemini CLI, Kimi Code, DeepSeek CLI or any other built-in or custom ACP adapter. Check the active login in each client, especially if it uses an OS keyring. In **Swarm → Chat → New / Saved**, choose the account that will lead the conversation. See [project accounts and shared models](docs/project-accounts.md) for profile folders, MCP delegation and the optional Thisbe interface.

For API workers, select a preset again under **Connected Providers** to create a separate connection with a new key name. Use **Add account → API connection** to enable each connection and model for the project. See [ten Kimi and ten DeepSeek accounts](docs/project-accounts.md#use-ten-kimi-and-ten-deepseek-api-accounts) for setup and batching.

### Use two API accounts with the same model

In **Providers**, add a connection for each account. Give each one a unique
name and its own API key environment variable. The URL and model can match.
For example, with connections named `work` and `personal`, an MCP client can
send these arguments to `delegate_parallel` if both accounts offer `coder`.

```json
{"tasks":[
  {"model":"work/coder","prompt":"Suggest a test for an empty list."},
  {"model":"personal/coder","prompt":"Suggest a test for a one-item list."}
]}
```

The prefix chooses the API connection. It does not switch the login used by
an installed coding agent. Keep API keys out of prompts and tool arguments.

### Use models on other machines

One Murmur is enough. The other machines only need to run the models.

| The machine is | Connect it with |
| --- | --- |
| Yours, on your home network or VPN, such as Tailscale | **Providers → Add a machine**. Enter a name and its address, such as `192.168.1.20` for Ollama or `192.168.1.20:8000` for another server |
| Yours, but often on other networks | Thisbe |
| Someone else's | Thisbe |

**Directly.** The model server has to accept connections from the network. Ollama has no login, so everyone who can reach it can use and delete its models. Never open it to the internet.

**Through [Thisbe](https://github.com/nypoet/thisbe).** The machine with the models needs only Thisbe and Ollama. No ports are opened and no VPN is needed. Its owner chooses who may use which model in which project, can set hours and a daily limit, and can pause sharing at any time. Machines that you add directly are never passed on to others. See [Share hardware through Thisbe](docs/project-accounts.md#share-hardware-through-thisbe) for the model names to use.

### Delegate to a local coding agent

From a loopback MCP client, use `antigravity-cli/default`, `codex-cli/default` or `claude-cli/default` in
`delegate` or `delegate_parallel` to start the installed, signed-in CLI. Replace
`default` with a model name to override the CLI's choice. For example, the
following arguments ask Codex to check a calculation.

```json
{"model":"codex-cli/default","prompt":"What is seven times six?","timeout_secs":60}
```

Each attempt starts in a new temporary directory unless you supply an absolute
`workspace` directory. The CLI runs as the daemon user with its own permissions
and may use your subscription. The temporary directory only sets the working
directory. Each attempt has one deadline, including streaming and process exit.
`verify_cmd` and `retries` work as for other models.

A remote client cannot start these CLIs. A single CLI target causes rejection of
the entire remote batch before any task runs. These targets are not available
through the HTTP chat gateway.

---

## Control Agents from Murmur

See the [vendor compatibility guide](docs/vendor-compatibility.md) for launch commands, live chat support and test coverage.

For activity from a terminal or IDE, open **Providers → Agent activity** and follow the [hook setup guide](docs/hooks.md). Viewing activity and controlling a chat are separate permissions.

Turn on **Models → Agent Control**, select a project node in **Swarm**, then open **Chat**. A single open conversation is selected automatically. For multiple conversations, use the title and ID suffix to choose one. **New / Saved** starts a separate session or continues a closed chat using an installed ACP adapter. The adapter determines whether it can list and load chats. Murmur only sends slash commands advertised for that session. Run other commands in the vendor client.

- **Codex** uses its local shared Unix socket. **Send** or Enter steers the current turn while Codex is working. **Queue** leaves a message for the next turn and shows it as pending until Codex takes it. When idle, Codex picks up the message through its native queue. Murmur checks the server, thread and project directory before sending and requires a matching turn ID to steer. Approvals stay in the original client. If the connection drops during a send, check Codex before retrying.
- **Claude Code** lists open chats with `claude agents --json` and shows recent messages read-only when the installed adapter includes Claude Agent SDK 0.3.355 or newer. **OpenCode** lists running sessions when `MURMUR_OPENCODE_ADDR` points to an existing loopback server. Discovery is read-only.
- Other clients can report activity through native hooks or ACP. Where live access is unavailable, use the original client for that conversation.

Swarm Chat renders user and agent messages with rust-glass, including lists, tables and fenced code with a **Copy** button. Hover over a web link to see its destination and click to open it. Tool details and approval prompts stay literal. Chat expands the inspector on wider screens. Select text to copy the rendered prose, or choose **Copy** on a message for its original Markdown.

When an ACP agent sends a structured question, open **Ask** next to its card or answer in **Chat**. Both views share the same draft and page. Use **Back** and **Next** to review a set, then **Answer** to send it once. Type a custom answer when the form allows it. The selected live Codex conversation also supports async questions while its turn is active. Murmur rechecks question IDs and titles before sending and never queues stale answers. Ordinary messages stay in Chat.

Swarm mixes action colors with the worker’s provider colors on cards, connections and sparks. Local engines keep their assigned hardware colors. New output moves a highlight around the card from its connection. It settles when output stops. An amber notch marks a pending ACP permission request.

Fleet availability comes from model-list checks. A missed check removes a node from the online count and shows **Unconfirmed**. A second failure shows **Offline**. Hover for the last success. A valid empty catalog means the service answered with no usable models. A model listing alone cannot establish that inference will succeed.

**Example setup for Claude Code**

1. Install [Claude Code](https://code.claude.com/docs) and sign in to it. Murmur uses that installation and never sees the sign-in. Then install the adapter, which needs Node.js:
   ```bash
   npm install -g @agentclientprotocol/claude-agent-acp
   ```
2. In the **Models** tab, turn on the switch under **Agent Control**. In a browser, first run this on the machine `murmurd` runs on, and paste the key it prints. The browser remembers it. The desktop app needs no key.
   ```bash
   murmurd --agent-key
   ```
3. In the **Swarm** tab, click the node in the middle, open **Chat**, and start an agent with the full path of a folder. **Saved chats** lists the chats Claude Code has kept for that folder on this machine, so you can continue one of them.

An agent waits, marked **NEEDS YOU**, until you answer its request. **Stop** ends what it is doing, and **End** closes it. Turning the switch off, or stopping `murmurd`, ends every agent and what it started.

**Before you use it:**
- An approved command runs as you, with your files and your network access. Read it first: the command or edit is shown in full, above the agent's own description of it.
- If the same question keeps coming up, you can stop it for one agent: edits to files in its folder (except hidden ones), one exact command, or web searches. Everything else keeps asking. **Allowed** above the chat lists what you allowed and takes it back, and it all ends with the agent.
- **Approve everything**, when you start an agent, lets it run any command and change any file you can, without asking. It is off each time, it only counts for that agent, and it can only be used on the machine `murmurd` runs on. The agent can also approve requests of your other agents then. Questions still wait for you, and **Stop** still works.
- An allowed command can do something else later, because the agent may change the files it uses. Be careful when you allow both edits and a command such as `npm test`.
- Claude Code asks before it runs commands, changes files, uses the web, or calls MCP tools. It can read files in the folder without asking. Murmur doesn't make other agents ask: their own settings decide that.
- Close a saved chat in the terminal or editor before you continue it in Murmur. Two open copies don't see each other's messages. If Murmur can't check whether a Claude Code or Codex chat is still open, it doesn't continue it and says so. What you allowed in it before is asked again.
- The live reader keeps recent chat text in memory. Native hooks can separately send content to local traces. Review hook settings before enabling them.

---

## Configuration (`~/.config/murmur/config.toml`)

Murmur runs with zero configuration required. To customize bind address, engine URLs, retention, appearance, or remote/cloud nodes, edit `~/.config/murmur/config.toml`:

```toml
host = "127.0.0.1"
port = 11435
# Web apps on other sites that may call Murmur from a browser (localhost always can).
allowed_origins = ["https://chat.example.com"]
# Start and control agents from the app (see Control Agents from Murmur).
agent_control = false
models_dir = "/path/to/models"
secrets_env_path = "/home/you/.config/murmur/secrets.env"
wake_lock = "on-inference"

[backends]
ollama_url = "http://127.0.0.1:11434"
lmstudio_url = "http://127.0.0.1:1234"
llama_server_url = "http://127.0.0.1:8080"
vllm_url = "http://127.0.0.1:8000"
sglang_url = "http://127.0.0.1:30000"
mlx_url = "http://127.0.0.1:8081"
unsloth_url = "http://127.0.0.1:8888"
strata_url = "http://127.0.0.1:11436"

[storage]
db_path = "/home/you/.local/share/murmur/telemetry_history.sqlite3"
benchmarks_path = "/home/you/.local/share/murmur/model_benchmarks.json"
raw_retention_days = 7
rollup_retention_days = 365

[ui]
accent_preset = "pro-monochrome"
reduce_transparency = false
reduce_motion = false
glass_tint = 0.35

[[remote_nodes]]
name = "nous"
url = "https://inference-api.nousresearch.com/v1"
ephemeral = true
api_key_env = "NOUS_API_KEY"
protocol = "openai"

[[remote_nodes]]
name = "gpu-box"
url = "http://100.64.0.10:11435"
ephemeral = false
protocol = "openai"
```

---

## Security & Safety Design

- **Memory Safety:** `#![forbid(unsafe_code)]` is enforced across `murmur-core`, `murmur-daemon`, and `murmur-gui`.
- **Safe Default Bind:** `murmurd` binds exclusively to `127.0.0.1:11435` unless explicitly configured otherwise.
- **Loopback + CSRF Protection:** Local admin endpoints (`/api/v1/secrets`, `/api/v1/providers/test`, `/api/v1/providers/nodes`, `/api/v1/onboarding/*`) reject non-loopback peers (even if `host = "0.0.0.0"`) and block cross-origin browser `Origin` headers with `403 Forbidden`.
- **Browser Guard:** Web pages can only use the gateway, traces, and live stream if they are served from localhost or listed in `allowed_origins`. Admin endpoints and `/mcp` accept localhost pages only. Behind a reverse proxy on the same machine, list the public origin in `allowed_origins`. CLI tools, SDKs, hooks, and peer Murmur nodes are unaffected.
- **MCP Guard:** `/mcp` blocks cross-origin browser requests the same way. Clients on other machines can use `list_fleet`, `delegate`, `delegate_parallel`, `report_status`, and `route_task`. Tools that run commands, write files, or change settings require loopback. This includes CLI targets and `verify_cmd` in both delegation tools.
- **Agent Control:** Off by default. Every request needs a key, also the one that turns it on, so that what an agent runs can't simply approve the agent's next request. `murmurd` creates the key in `~/.config/murmur/agent-local.key`, which only your user can read; the desktop app reads it from there. Delete the file and restart `murmurd` to replace it. An agent runs as you too, so don't approve a command that reads this file. Requests from other machines need the token from `murmurd --new-agent-token` instead. Murmur has no HTTPS of its own, so don't send that token over a network you don't trust. In a browser, only Murmur's own page is accepted. Each approval answers one request, once, unless you allow edits in the folder, one exact command or web searches for that agent. That is kept in memory, never covers hidden files or the agent's subagents, and ends with the agent. The agent's own "always allow" options are not offered. Agents don't get the key or the token, and approvals are not available through MCP. Don't approve commands that run `murmurd --agent-key` or `murmurd --new-agent-token`, or change Murmur's files, because an agent could use them to get control.
- **Secret Isolation:** API keys saved through the GUI are written atomically to `~/.config/murmur/secrets.env` with `chmod 0600` permissions, wrapped in redacted `SecretString` types, never echoed by API endpoints, and never written to `config.toml` or logs.
- **Non-Destructive Auto-Configure:** Optional orchestrator setup previews exact target files before writing and creates a `.murmur.bak` backup of any pre-existing file.

---

## Workspace Architecture

- `crates/murmur-core`: Config, engine & provider presets, `0600` secret manager, model registry, memory fit analysis, hardware collectors, SQLite telemetry + FTS5 trace store, and shared API/Swarm DTOs.
- `crates/murmur-daemon` (`murmurd`): Axum multi-protocol inference router, Streamable HTTP MCP server, lifecycle hook receivers, OTLP ingest, benchmark runner, wake-lock manager, and WebSocket event broadcaster.
- `crates/murmur-gui` (`murmur`): Native Vulkan/wgpu Liquid Glass desktop app (`rust_glass`), Elastic Multi-Core Swarm visualizer, 3-step Setup Wizard, Slots, Performance, Models & Settings, Benchmarks, and Traces tabs.

---

## License & Attribution

Released under the **MIT + NO CLAUDE License (`MITNC-1.0`)**. See [LICENSE](LICENSE) for full terms.

Bundled vendor, engine, and harness brand icons (`assets/brands/*.png`) are sourced from the MIT-licensed [`@lobehub/icons`](https://github.com/lobehub/lobe-icons) collection. All trademarks belong to their respective owners.
