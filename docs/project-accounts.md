# Project accounts and shared models

## Choose a login for a project

Use the vendor's own sign-in flow with a separate profile directory for each account. Confirm the intended identity in the vendor client. Some profiles can inherit settings or use an operating system credential store. A separate folder alone does not prove a different billing identity.

In the native **Providers** tab, select **Add account → Agent login**, choose a vendor, enter a unique name such as `review`, and supply the existing profile directory and exact project folder. Repeat for each login. The same profile can be registered separately for a second project. Two registrations in one project cannot reuse a name or point the same vendor at the same directory.

| Vendor | Directory to register | Named worker target |
| --- | --- | --- |
| [Claude Code](https://code.claude.com/docs/en/authentication) | `CLAUDE_CONFIG_DIR` | `claude-cli/default` or a supported CLI model |
| [Codex](https://developers.openai.com/codex/config-advanced/) | `CODEX_HOME` | `codex-cli/default` or a supported CLI model |
| [Hermes](https://hermesagent.com/docs/user-guide/profiles) | `HERMES_HOME` | `hermes-acp/default` |
| [OpenCode](https://opencode.ai/docs/cli/providers) | `XDG_DATA_HOME`, the parent of OpenCode's data directory | `opencode-acp/default` |
| [Google Antigravity](https://antigravity.google/docs/cli/reference/) | Dedicated home for the installed `agy acp` process | `antigravity-acp/default` |
| [Google Gemini CLI](https://geminicli.com/docs/get-started/configuration-v1/) | `GEMINI_CLI_HOME` | `gemini-cli-acp/default` |
| [Kimi Code](https://moonshotai.github.io/kimi-cli/en/configuration/env-vars.html) | `KIMI_SHARE_DIR` | `kimi-acp/default` |
| DeepSeek CLI | Dedicated home for the installed ACP adapter | `deepseek-acp/default` |
| [Qwen Code](https://qwenlm.github.io/qwen-code-docs/en/users/configuration/settings/) | `QWEN_HOME` | `qwen-code-acp/default` |
| [Mistral Vibe](https://docs.mistral.ai/vibe/code/cli/configuration) | `VIBE_HOME` | `mistral-acp/default` |
| [Cline](https://docs.cline.bot/getting-started/config) | `CLINE_DIR` | `cline-acp/default` |
| [Kiro CLI](https://kiro.dev/docs/cli/chat/configuration/) | `KIRO_HOME` | `kiro-acp/default` |
| [Grok CLI](https://docs.grok.com/build/settings/reference) | `GROK_HOME` | `grok-acp/default` |
| Goose | `GOOSE_PATH_ROOT` | `goose-acp/default` |
| Poe via OpenCode | `XDG_DATA_HOME` | `poe-acp/default` |

The picker also offers Cursor Agent, MiniMax CLI, GLM, Aider, Roo Code, Amp, Droid, Auggie and Custom ACP. These get a dedicated home and separate user configuration and data directories in the launched process. The custom command must be configured on this machine. Check [adapter compatibility](vendor-compatibility.md) before relying on a client for saved sessions or delegation. Murmur can register a profile before the adapter is installed. Only installed workers appear in project discovery.

Use **Swarm → Chat → New / Saved** to select the project, agent and account. The conversation you speak to leads the work. Try “Ask another account enabled for this project to review this change.” The lead agent chooses the worker, subject to the vendor's capabilities and your permissions. You can also name a specific account. If a worker needs an interactive decision, open a chat with that account and give it the task there.

An ACP adapter that advertises HTTP MCP gets a session-specific Murmur server on new and resumed named chats. Its headers select the project, identify the caller and exclude that caller from the choices. Other clients can use a configured Murmur MCP server with an absolute `workspace` and `caller_account` on `list_fleet`, `delegate` and `delegate_parallel`. For clients without these headers the caller name is advisory. For example, a client signed in as `lead` can call `delegate_parallel` with the following arguments after discovering both targets in `project_accounts`.

```json
{
  "workspace": "/work/example",
  "caller_account": "lead",
  "tasks": [
    {"model": "codex-cli/default", "account": "writer", "prompt": "Suggest a change to the parser."},
    {"model": "claude-cli/sonnet", "account": "review", "prompt": "Review the parser for empty input."}
  ]
}
```

ACP workers use the profile's configured model for one new turn. They receive no additional Murmur MCP server and cannot approve permission prompts. CLI workers use their installed vendor client. To link the vendor's own tool hooks to the originating worker, refresh the Murmur-generated Codex, Claude Code or Antigravity hooks through **Providers → Agent activity** and review them in the vendor client. A vendor must pass the worker environment to its hooks.

The local registry is `agent-accounts.toml` next to the default Murmur configuration. It stores names, vendors, directories and API connection and model references. The vendor and the provider connection retain their own credentials. **Remove** disables new launches through the registration. Stop existing chats separately. Existing terminal chat discovery uses the default vendor profile. Registration is a local routing preference. A worker still has its vendor's permissions and access to files available to the daemon user.

## Connect Poe or Anthropic directly

On the computer that will run requests, open **Providers → Connected Providers**. Pick a preset, paste the key into the masked field, click **Test**, then **Add**. Leave the variable name in its own field. The key stays on that computer. To use the connection for project delegation, select **Add account → API connection** and choose the exact model ID and project.

- **Poe API** uses [a Poe API key](https://poe.com/api/keys) in `POE_API_KEY`. Murmur checks the [authenticated point balance](https://creator.poe.com/docs/resources/usage-api) before listing [public models](https://creator.poe.com/api-reference/listModels). The check sends no prompt. Use `poe/<model-id>` for direct requests. The separate `poe-acp/default` agent requires OpenCode.
- **Anthropic Claude** uses an [Anthropic API key](https://platform.claude.com/docs/en/manage-claude/api-keys) in `ANTHROPIC_API_KEY` and the native Messages protocol. Testing checks model discovery. A successful test alone cannot confirm billing or access to a particular model.

For an existing connection, click its **edit key** row, paste a replacement, click **Test**, then **Save Key**. Selecting the vendor preset again prepares a separate account. An environment variable in the daemon process takes precedence over a saved key. If Murmur reports an override, update that variable and restart the daemon, or add a separate account with a different variable name. When reporting problems, share only the status code and the short error shown by Murmur.

## Use ten Kimi and ten DeepSeek API accounts

1. In **Providers → Connected Providers**, select Kimi and add the first connection. Pick the same preset again for each additional key. Murmur suggests unused names such as `kimi-2` and `KIMI_API_KEY_2`. Repeat with DeepSeek. The connections can share a URL and model. Use a separate key for each login.
2. Open **Add account → API connection**. Select the connection, choose or enter its exact upstream model ID, give the account a unique name and select the project folder. Click **Enable for project** and repeat. Keyed provider presets and custom connections are supported. Dynamic nodes and Google Application Default Credentials are excluded.
3. In a project chat, ask the lead agent to use the enabled accounts, or name one. For example, “Ask kimi-2 to review this diff and deepseek-3 to propose tests.” The agent must support Murmur MCP. API accounts run model requests. Use **Agent login** for an interactive vendor chat.

A local MCP client uses the exact `name` and `model` from each `list_fleet.project_accounts` entry as `account` and `model`. Include the absolute `workspace` and select the account on each task. A batch of 20 tasks has up to 16 in flight at a time and returns all 20 results in request order. Missing keys, removed grants and mismatched targets fail the named request. The provider controls rate limits and billing.

Removing a project registration leaves the underlying provider connection available through normal gateway routing. Remove the connection separately to stop that use. Keep keys out of prompts and MCP arguments.

## Share hardware through Thisbe

Sharing is off until both people enable the project in Thisbe and the owner grants access to specific models. Thisbe enforces project membership, revocation, schedules, limits and the owner's approval. Named accounts and subscriptions are excluded. The owner can see input while the model processes it. Avoid sending secrets. Private routing suppresses prompt, completion and upstream error text in Murmur telemetry on both ends. It cannot control what the initiating agent or inference engine records.

A local MCP caller supplies the absolute project directory to `list_fleet`. Pick a `peer_models` ID such as `thisbe/alex/box/coder` or use `thisbe/auto` to select the first available model ticked for automatic use in that project. Ordinary `auto` retains its existing routing. Set `stay_home: true` to prohibit Thisbe use for a task or batch. The result reports the person and actual model. A refusal or broken stream ends the request. The caller can explicitly choose its own model afterward.

### Local service contract

- The requester uses Thisbe's user-only `models.json` under `THISBE_HOME` or the system data directory for Thisbe. It accepts version 1 and a literal HTTP IPv4 loopback URL. It passes a bearer key only to that service.
- Both discovery at `GET /v1/peers` and dispatch at `POST /v1/peers/{id}/chat/completions` send `X-Thisbe-Folder` as percent-encoded UTF-8. Discovery requires a matching `X-Thisbe-Project` response. Automatic dispatch sets `X-Thisbe-Auto: 1`. The response must identify the selected person and model in `X-Thisbe-Person` and `X-Thisbe-Model`. Missing or mismatched identity stops the request.
- Loopback OpenAI-compatible callers can also use an explicit Thisbe model ID at `/v1/chat/completions` with the same folder header. Omit the header to keep ordinary calls out of peer routing. `X-Murmur-Stay-Home` blocks peer use.
- On the owner's daemon, check `/health` for `private_requests` version 1 and select only `/v1/models` entries with `place` equal to `own`. Thisbe submits the exact local model ID at `/v1/chat/completions` with `X-Murmur-Private: 1` and a percent-encoded display name in `X-Murmur-Peer`. The owner route accepts loopback requests only. Model aliases, ambiguous IDs, remote nodes and hosted services are excluded. Local engine configuration is trusted. Only register engines that run on the owner's hardware.
- The owner's Thisbe can include `X-Murmur-Peer-Nodes` and `X-Murmur-Peer-Models` on this loopback POST. The counts cover available resources granted to the requesting machine for this project when the request starts. Today that means one local node and the number of distinct granted models currently listed as `own`. Only count future provider endpoints when the sharing service explicitly approves and supports them. These positive integers are display metadata and have no role in authorization or routing.
- Swarm shows the counts on the active Thisbe card, hover text and inspector. Missing, malformed or conflicting counts give a generic Thisbe peer label. Completed requests contribute no counts.
- Between requests the owner's Swarm reads `GET /api/v1/swarm/lending` on its local daemon. This requires the local key and a loopback connection. The daemon reads Thisbe's authenticated `GET /v1/lending` separately from the requester interface. Grant details stay out of shared snapshots, events and replay.
- **Providers → Connected Providers** shows, under **Shared computers**, every computer whose models an active project may use, also when nothing is shared in return. Projects are known from agent hooks. A model offered for two projects counts once. In a browser this needs the agent key. Without Thisbe the list does not appear.
- **Swarm** lists the same computers in the machine bar at the bottom, also while nobody uses them. They are not counted as nodes. Hover over one to see its models.
- A connected person with current grants stays visible. Idle counts cover distinct ready models across their projects. Open the inspector to see each project's grants, pauses, last heartbeat and recent activity. **Sharing settings** runs `thisbe web --settings` on desktop. A lost connection shows **Reconnecting** after 90 seconds without a heartbeat, then drops after 150 seconds. Revoking all grants removes idle presence on the next refresh. Older services can still show activity while a request runs.
- A waiting or active local inference takes priority. An incoming local request interrupts an existing borrowed stream. Requests made directly to an engine outside Murmur are invisible to this check. A separate LAN daemon needs its own verified private path. The local API does not forward private requests to it.
