//! A single delegated ACP turn. No chat is registered with Agent Control.
use super::{AccountLaunch, Agent, AgentEvent, Events, Launch, harnesses};
use murmur_core::{AgentAccount, AppConfig};

const INTERACTIVE: &str =
    "This worker needs permission or input. Open its account in Swarm Chat to review the request.";
const MAX_OUTPUT: usize = 4 * 1024 * 1024;

pub(crate) fn named_worker_installed(vendor: &str, config: &AppConfig) -> bool {
    harnesses::account_installed(vendor, config.custom_acp_command.as_deref())
}

pub(crate) async fn run_worker(
    config: &AppConfig, account: &AgentAccount, prompt: &str, delegate_id: &str,
) -> Result<String, String> {
    let custom = config.custom_acp_command.as_deref();
    let (_, id) = harnesses::account_harnesses(custom)
        .find(|(vendor, _)| *vendor == account.vendor)
        .ok_or("Unsupported named ACP worker.")?;
    let launch = harnesses::build_launch(Some(id), custom, &config.secrets_env_path)?;
    one_turn(launch, account, prompt, delegate_id).await
}

async fn one_turn(
    mut launch: Launch, account: &AgentAccount, prompt: &str, delegate_id: &str,
) -> Result<String, String> {
    if prompt.trim().is_empty() {
        return Err("A worker needs a prompt.".into());
    }
    launch.worker = true;
    launch.approve_all = false;
    launch.account = Some(AccountLaunch { profile: account.clone(), port: 0 });
    launch.env.push(("MURMUR_DELEGATE_ID".into(), delegate_id.into()));
    let (agent, mut events) = Agent::start(launch, &account.project, None).await
        .map_err(|_| "Cannot start this worker. Check the adapter and sign in to the selected profile.")?;
    let result = match agent.prompt(prompt) {
        Ok(()) => completed_text(&mut events).await,
        Err(error) => Err(error),
    };
    // stop closes the order channel, cancels an unfinished turn and reaps the process.
    agent.stop().await;
    result
}

async fn completed_text(events: &mut Events) -> Result<String, String> {
    let mut started = false;
    let mut answer = String::new();
    while let Some(event) = events.recv().await {
        match event {
            AgentEvent::User(_) => started = true,
            AgentEvent::Text(chunk) if started => {
                if answer.len().saturating_add(chunk.len()) > MAX_OUTPUT {
                    return Err("Worker output too large. Request a shorter answer.".into());
                }
                answer.push_str(&chunk);
            }
            AgentEvent::Permission { .. } | AgentEvent::Refused(_)
            | AgentEvent::Question { .. } | AgentEvent::AutoApproved(_) => {
                return Err(INTERACTIVE.into());
            }
            AgentEvent::TurnEnded { reason } if reason == "end_turn" && !answer.trim().is_empty() => {
                return Ok(answer);
            }
            AgentEvent::Ended { .. } | AgentEvent::TurnEnded { .. } => break,
            _ => {}
        }
    }
    Err("Worker did not complete a text response. Check the selected profile in Swarm Chat.".into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::sync::mpsc;

    async fn collect(events: Vec<AgentEvent>) -> Result<String, String> {
        let (sender, mut receiver) = mpsc::unbounded_channel();
        for event in events {
            sender.send(event).unwrap();
        }
        drop(sender);
        completed_text(&mut receiver).await
    }

    #[tokio::test]
    async fn returns_only_completed_turn_text() {
        let answer = collect(vec![
            AgentEvent::Text("Startup noise".into()),
            AgentEvent::User("Question".into()),
            AgentEvent::Thought("Private".into()),
            AgentEvent::Text("First".into()),
            AgentEvent::Text(" part".into()),
            AgentEvent::TurnEnded { reason: "end_turn".into() },
        ]).await;
        assert_eq!(answer.unwrap(), "First part");
        for terminal in [
            AgentEvent::TurnEnded { reason: "cancelled".into() },
            AgentEvent::TurnEnded { reason: "max_tokens".into() },
            AgentEvent::TurnEnded { reason: "error: private content".into() },
            AgentEvent::Ended { error: None },
        ] {
            let e = collect(vec![
                AgentEvent::User("Question".into()), AgentEvent::Text("Partial".into()), terminal,
            ]).await.unwrap_err();
            assert!(!e.contains("Partial") && !e.contains("private content"));
        }
        for event in [
            AgentEvent::Question {
                id: 1, message: "Choose".into(), form: serde_json::Value::Null,
            },
            AgentEvent::Refused(serde_json::Value::Null),
            AgentEvent::Permission {
                id: 1, call: serde_json::Value::Null, options: vec![], allowance: None,
            },
        ] {
            assert_eq!(collect(vec![event]).await.unwrap_err(), INTERACTIVE);
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn delegated_profiles_start_fresh_without_mcp_and_decline_permissions() {
        // Only a fixture shell is launched. It rejects missing worker attribution,
        // a global login, a saved chat request or a nested MCP server.
        const FIXTURE: &str = r#"
[ "$MURMUR_DELEGATE_ID" = "cli-42" ] || exit 1
[ "$MURMUR_ACCOUNT" = "fixture" ] || exit 2
case "$1" in
  hermes) [ "$HERMES_HOME" = "$PWD/fixture" ] || exit 3 ;;
  opencode|poe) [ "$XDG_DATA_HOME" = "$PWD/fixture" ] || exit 4 ;;
  antigravity|deepseek|custom) [ "$HOME" = "$PWD/fixture" ] || exit 5 ;;
  gemini-cli) [ "$GEMINI_CLI_HOME" = "$PWD/fixture" ] || exit 6 ;;
  kimi) [ "$KIMI_SHARE_DIR" = "$PWD/fixture" ] || exit 7 ;;
  *) exit 8 ;;
esac
send() { echo "{\"jsonrpc\":\"2.0\",$1}"; }
while read -r l; do
  id=$(echo "$l" | sed 's/.*"id":\("*[^",}]*"*\).*/\1/')
  case "$l" in
    *'"initialize"'*) send "\"id\":$id,\"result\":{\"protocolVersion\":1,\"agentCapabilities\":{\"mcpCapabilities\":{\"http\":true}}}" ;;
    *'"session/new"'*'"mcpServers":[]'*|*'"mcpServers":[]'*'"session/new"'*)
      send "\"id\":$id,\"result\":{\"sessionId\":\"fresh\"}" ;;
    *'"session/prompt"'*)
      turn=$id
      case "$l" in
        *'"review"'*)
          send '"method":"session/update","params":{"sessionId":"fresh","update":{"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"Reviewed"}}}'
          send "\"id\":$id,\"result\":{\"stopReason\":\"end_turn\"}" ;;
        *'"edit"'*)
          send '"id":7,"method":"session/request_permission","params":{"sessionId":"fresh","toolCall":{"toolCallId":"x","rawInput":{"command":"example"}},"options":[{"optionId":"ok","name":"Allow","kind":"allow_once"},{"optionId":"no","name":"Reject","kind":"reject_once"}]}' ;;
      esac ;;
    *'"optionId":"no"'*) echo rejected > decision; send "\"id\":$turn,\"result\":{\"stopReason\":\"end_turn\"}" ;;
    *'"session/cancel"'*) exit 0 ;;
    *) exit 5 ;;
  esac
done
"#;
        for vendor in ["opencode", "poe", "hermes", "antigravity", "gemini-cli", "kimi", "deepseek", "custom"] {
            let dir = tempfile::tempdir().unwrap();
            let project = dir.path().canonicalize().unwrap();
            let account = AgentAccount {
                name: "fixture".into(), vendor: vendor.into(), home: project.join("fixture"), project,
            };
            std::fs::create_dir(&account.home).unwrap();
            let launch = Launch {
                program: "sh".into(), approve_all: true,
                args: vec!["-c".into(), FIXTURE.into(), "mock-acp".into(), vendor.into()],
                ..Launch::default()
            };
            let result = one_turn(launch.clone(), &account, "review", "cli-42").await;
            assert_eq!(result.unwrap_or_else(|e| panic!("{vendor}: {e}")), "Reviewed");
            let error = one_turn(launch, &account, "edit", "cli-42").await.unwrap_err();
            assert_eq!(error, INTERACTIVE);
            assert_eq!(std::fs::read_to_string(account.project.join("decision")).unwrap(), "rejected\n");
        }
    }
}
