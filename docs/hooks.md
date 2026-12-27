# See agent activity in Swarm

## Terminal and editor sessions

Open **Providers → Agent activity** on the machine running `murmurd`. Choose **Configure** beside the agent to add Murmur’s MCP server and native hooks. **Copy URL** copies its local webhook address for manual setup. Hooks can send prompts, tool arguments and results to the daemon. Review the commands and their destinations before granting trust.

**MCP + hooks found** means Murmur recognized entries in configuration files. Each agent decides which callbacks it loads and trusts. **Hooks missing** means Murmur did not detect a forwarding entry. Use **Configure** or add the vendor’s event handler manually.

| Agent | Hook file | Next step |
| --- | --- | --- |
| Codex | `~/.codex/hooks.json` | Open `/hooks` in Codex and review the Murmur commands. If they are missing, restart Codex and resume the conversation. |
| Claude Code | `~/.claude/settings.json` | Review the commands in `/hooks`. Restart if needed. |
| Antigravity | `~/.gemini/config/hooks.json` | Check the `murmur-telemetry` entries and restart Antigravity. |
| Cursor | `~/.cursor/hooks.json` | Reload the window and review hooks in Settings. |
| Kimi Code CLI | `~/.kimi-code/config.toml (legacy ~/.kimi/config.toml)` | Review the Murmur hook block and restart Kimi. |
| Hermes | `~/.hermes/config.yaml` | Automatic setup needs system Python 3 with PyYAML. Review the commands under `hooks` and any prompts when Hermes restarts. |

Ask the agent to read a project file and watch its node in **Swarm**. If nothing appears, check that the hook points to the current local daemon port, that the agent can run `sh` and `curl`, and that the vendor has enabled that event. MCP access alone only exposes activity sent through MCP.

## Subagent output

Select a worker in **Swarm** to follow its output. Scroll up to pause following and return to the bottom to resume. The rate estimate starts with output and expires after three quiet seconds. Tool calls are separate events.

Murmur shows text as the adapter supplies it. Some terminal hooks supply only a final assistant message or tool activity. With Agent Control enabled on Unix, Murmur can also check the installed Codex app server about once per second for public messages from a running worker. It verifies the loaded parent chain first. This additional hook output goes only to local live viewers and is omitted from shared snapshots and traces.

## ACP sessions in Murmur

Enable **Models → Agent Control**. In **Swarm**, select a node, open **Chat**, choose an installed ACP adapter and enter the full project folder. **All** shows more adapters and installation hints. Use **Saved chats** if the adapter supports listing and loading sessions.

For a custom adapter, set `custom_acp_command` at the top level of Murmur’s `config.toml`, restart `murmurd` and select **Custom ACP**. Supply the executable followed by whitespace-separated arguments. The daemon launches it directly. The adapter controls which tool events and slash commands it reports. Run client-only commands in the original terminal or IDE.

## Other apps and scripts

Under **Providers → Agent activity → Other apps and scripts**, copy the URL and JSON template. Have your event handler POST `application/json` to `/api/v1/hooks/generic` when the matching event occurs. Replace the placeholders and omit credentials, prompts and private data.

```json
{"orchestrator":"MyAgent","session_id":"SESSION_ID","workspace":"PROJECT","event":"tool_start","task":"Read"}
```

Keep the same session and workspace across events. Use `tool_end` with `ok` for the result and `stop` when the turn ends. For delegated work, pair `subagent_start` and `subagent_stop` with the same `id`. The response’s `emitted` count tells you how many events Murmur recognized. This endpoint reports activity only.
