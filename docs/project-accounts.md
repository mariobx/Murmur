# Project accounts and shared models

## Choose a login for a project

Use the vendor's own sign-in flow with a separate profile directory for each account. Confirm the intended identity in the vendor client. Some profiles can inherit settings or use an operating system credential store. A separate folder alone does not prove a different billing identity.

In the native **Providers** tab, select **Add account**, choose a vendor, enter a unique name such as `review`, and supply the existing profile directory and exact project folder. Repeat for each login. The same profile can be registered separately for a second project. Two registrations in one project cannot reuse a name or point the same vendor at the same directory.

| Vendor | Directory to register | Named worker target |
| --- | --- | --- |
| [Claude Code](https://code.claude.com/docs/en/authentication) | `CLAUDE_CONFIG_DIR` | `claude-cli/default` or a supported CLI model |
| [Codex](https://developers.openai.com/codex/config-advanced/) | `CODEX_HOME` | `codex-cli/default` or a supported CLI model |
| [Hermes](https://hermesagent.com/docs/user-guide/profiles) | `HERMES_HOME` | `hermes-acp/default` |
| [OpenCode](https://opencode.ai/docs/cli/providers) | `XDG_DATA_HOME`, the parent of OpenCode's data directory | `opencode-acp/default` |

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

The local registry is `agent-accounts.toml` next to the default Murmur configuration. It stores names, vendors and directories. **Remove** disables new launches through the registration. Stop existing chats separately. Existing terminal chat discovery uses the default vendor profile. Registration is a local routing preference. A worker still has its vendor's permissions and access to files available to the daemon user.

## Share hardware through Thisbe

Sharing is off until both people enable the project in Thisbe and the owner grants access to specific models. Thisbe enforces project membership, revocation, schedules, limits and the owner's approval. Named accounts and subscriptions are excluded. The owner can see input while the model processes it. Avoid sending secrets. Private routing suppresses prompt, completion and upstream error text in Murmur telemetry on both ends. It cannot control what the initiating agent or inference engine records.

A local MCP caller supplies the absolute project directory to `list_fleet`. Pick a `peer_models` ID such as `thisbe/alex/box/coder` or use `thisbe/auto` to select the first available model ticked for automatic use in that project. Ordinary `auto` retains its existing routing. Set `stay_home: true` to prohibit Thisbe use for a task or batch. The result reports the person and actual model. A refusal or broken stream ends the request. The caller can explicitly choose its own model afterward.

### Local service contract

- The requester uses Thisbe's user-only `models.json` under `THISBE_HOME` or the system data directory for Thisbe. It accepts version 1 and a literal HTTP IPv4 loopback URL. It passes a bearer key only to that service.
- Both discovery at `GET /v1/peers` and dispatch at `POST /v1/peers/{id}/chat/completions` send `X-Thisbe-Folder` as percent-encoded UTF-8. Discovery requires a matching `X-Thisbe-Project` response. Automatic dispatch sets `X-Thisbe-Auto: 1`. The response must identify the selected person and model in `X-Thisbe-Person` and `X-Thisbe-Model`. Missing or mismatched identity stops the request.
- Loopback OpenAI-compatible callers can also use an explicit Thisbe model ID at `/v1/chat/completions` with the same folder header. Omit the header to keep ordinary calls out of peer routing. `X-Murmur-Stay-Home` blocks peer use.
- On the owner's daemon, check `/health` for `private_requests` version 1 and select only `/v1/models` entries with `place` equal to `own`. Thisbe submits the exact local model ID at `/v1/chat/completions` with `X-Murmur-Private: 1` and a percent-encoded display name in `X-Murmur-Peer`. The owner route accepts loopback requests only. Model aliases, ambiguous IDs, remote nodes and hosted services are excluded. Local engine configuration is trusted. Only register engines that run on the owner's hardware.
- A waiting or active local inference takes priority. An incoming local request interrupts an existing borrowed stream. Requests made directly to an engine outside Murmur are invisible to this check. A separate LAN daemon needs its own verified private path. The local API does not forward private requests to it.
