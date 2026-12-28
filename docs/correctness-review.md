# Murmur correctness review

Reviewed on December 28, 2026, starting at `cb30d82`. The [19 provider presets](review-provider-presets.md) and [23 ACP adapters](review-agent-compatibility.md) have separate reference tables. These tables distinguish documented support from behavior verified with a fixture.

## Scheduling

| Previously observed | Expected behavior after this change |
| --- | --- |
| An invalid expression could return success with an armed task and no timestamp. | REST and MCP reject the schedule before inserting a record. Both check delay arithmetic. |
| A weekday range ending in 7 could fail. A restricted day of month and weekday had to match together. February 29 could fall outside the search. | Weekday 7 maps to Sunday after range expansion. Either restricted day matches per [crontab](https://man7.org/linux/man-pages/man5/crontab.5.html). Date-based search covers the eight-year leap-day gap across non-leap centuries. |
| Restart recovery advanced a temporary record while the due scanner still read an old timestamp from SQLite. An interrupted job could stay running. | Recovery persists the next eligible time. Interrupted one-shots end with an unknown result and are never replayed automatically. |
| An observed timer could receive a successful run count with no vendor event. | Expiry retires the timer without crediting a run. A delayed pause or resume cannot revive a killed record. |
| Losing the caller could drop the worker responsible for clearing the running flag. | Explicit cancellation still stops the worker. Disconnecting a caller leaves the worker responsible for recording the result. |

## Providers, agents and measurements

- Provider Test and fleet discovery share model-list validation. Colab needs a recognizable catalog from the configured endpoint. An unrelated server on the default local port cannot establish that a configured tunnel is up.
- The endpoint builder preserves versioned provider roots. Direct OpenAI Chat Completions uses the [documented completion limit](https://developers.openai.com/api/reference/resources/chat/subresources/completions/methods/create). Existing gateway limits are left alone.
- Native [Anthropic streams](https://platform.claude.com/docs/en/build-with-claude/streaming) and [Gemini streams](https://ai.google.dev/api/generate-content) use their own request and response formats for benchmarks. The fixtures check header selection, token counts, terminal events and rejection of interrupted or refused results. Remote measurements omit local GPU readings. Older remote power values are suppressed in the inspector.
- Named profiles clear inherited provider key variables. The CLI launcher uses the executable found during discovery. It distinguishes an incomplete stream from a completed answer and separates nested Claude output.
- Existing tests check approval handling, restricted origins, profile selection, project scope, private worker metadata, grant counts and revocation. These are regression checks for documented controls. A passing run cannot establish the absence of defects.

## Verification

Run the following in the workspace root with dependencies cached. The integration tests use loopback servers. Headless rendering requires a working graphics backend.

```sh
cargo +stable test --locked --offline --workspace --lib --bins --tests -- --test-threads=2
cargo +stable clippy --locked --offline --workspace --all-targets -- -D warnings
```

The review run on Linux passed 665 tests and strict Clippy. One opt-in Claude account test stayed disabled. macOS, Windows, WebAssembly, model entitlements and live vendor billing were outside the fixture run. No commands in this review create scheduled jobs on the running daemon.
