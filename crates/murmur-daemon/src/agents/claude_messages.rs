//! Reads the text of a Claude Code chat that is open on this machine. Read-only.
//!
//! Claude Code's chat files have no stable form, so this asks the official Claude Agent SDK, with
//! its `getSessionMessages()`. Nothing is installed for it: the SDK comes with the
//! `claude-agent-acp` adapter. Errors name no folder and no text, so they are safe to show and log.

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use serde_json::{Value, json};
use tokio::io::AsyncReadExt;
use tokio::process::Command;
use tokio::time::timeout;

use crate::cli_bridge::find_in_path;

const LIMIT: Duration = Duration::from_secs(5);
const MAX_OUTPUT: u64 = 8 * 1024 * 1024;
/// The first version known to say who wrote each message. Older ones may leave that out.
const MIN_SDK: [u64; 3] = [0, 3, 355];

const NEEDS_SDK: &str = "To read this chat here, install Node.js and the Claude Code adapter: npm install -g @agentclientprotocol/claude-agent-acp";
const OLD_SDK: &str = "To read this chat here, update the Claude Code adapter: npm install -g @agentclientprotocol/claude-agent-acp";
const NOT_OPEN: &str = "This chat is no longer open in this folder. Choose an open chat again.";
const UNREADABLE: &str = "This chat can't be read here. Read it in Claude Code.";

/// Prints where the chat belongs, and its newest messages, oldest first. Thinking, tool arguments and
/// results are dropped here already. The sizes only keep the output small: [`messages`] decides.
const SCRIPT: &str = r#"
const [sdk, id, dir] = process.argv.slice(1);
const { getSessionInfo, getSessionMessages } = await import(sdk);
const info = await getSessionInfo(id, { dir });
const all = info ? await getSessionMessages(id, { dir }) : [];
const rows = [];
let room = 2000000;
// Tool-only rows must not exhaust the SDK output budget before we reach chat text.
let toolRoom = 64;
for (let i = all.length - 1; i >= 0 && rows.length < 1024 && room > 0; i--) {
  const { type, session_id, message, origin, is_meta, isCompactSummary, parent_tool_use_id } = all[i];
  const content = typeof message?.content === "string" ? [{ type: "text", text: message.content }] : message?.content ?? [];
  const texts = content.filter((block) => block.type === "text").map((block) => String(block.text).slice(0, 20000));
  const hidden = !!(is_meta || isCompactSummary || parent_tool_use_id);
  const tools = hidden || type !== "assistant" || !toolRoom ? [] : content
    .filter(b => b.type === "tool_use" && !b.hidden && !b.private && typeof b.name === "string"
      && b.name.length > 0 && b.name.length <= 96 && !/[^a-zA-Z0-9_.:\/-]/.test(b.name))
    .slice(-toolRoom).map(b => b.name);
  if (texts.length === 0 && tools.length === 0) continue;
  toolRoom -= tools.length;
  room -= texts.join("").length;
  rows.push({ type, id: session_id, origin: origin?.kind, hidden, texts, tools });
}
process.stdout.write(JSON.stringify({ id: info?.sessionId, cwd: info?.cwd, rows: rows.reverse() }));
"#;

/// Reads the newest messages of a chat that is open in exactly this folder, oldest first, as
/// user and agent text plus public tool names.
///
/// `user` is only what the person typed. Everything Claude Code or another program added is left
/// out, and so is a message whose writer is unknown.
pub(super) async fn read(folder: &Path, id: &str, open: &[Value]) -> Result<Vec<Value>, String> {
    let folder = tokio::fs::canonicalize(folder)
        .await
        .map_err(|_| "The folder can't be opened.")?;
    if !open.iter().any(|chat| chat["id"] == id) {
        return Err(NOT_OPEN.into());
    }
    let node = find_in_path("node").ok_or(NEEDS_SDK)?;
    let adapter = find_in_path("claude-agent-acp").ok_or(NEEDS_SDK)?;
    let output = run(&node, &find_sdk(&adapter)?, &folder, id, LIMIT).await?;
    messages(&output, &folder, id)
}

/// The SDK that belongs to the adapter, found as Node.js would find it.
fn find_sdk(adapter: &Path) -> Result<PathBuf, String> {
    // The program in PATH is a link into the package.
    let adapter = adapter.canonicalize().map_err(|_| NEEDS_SDK)?;
    let found = adapter
        .ancestors()
        .map(|dir| dir.join("node_modules/@anthropic-ai/claude-agent-sdk"));
    let package = found
        .into_iter()
        .find(|dir| dir.join("sdk.mjs").is_file())
        .ok_or(NEEDS_SDK)?;
    let about = std::fs::read(package.join("package.json")).map_err(|_| NEEDS_SDK)?;
    let about: Value = serde_json::from_slice(&about).map_err(|_| NEEDS_SDK)?;
    if about["name"] != "@anthropic-ai/claude-agent-sdk" {
        return Err(NEEDS_SDK.into());
    }
    let version = about["version"].as_str().unwrap_or("");
    let numbers: Vec<u64> = version
        .split('.')
        .map_while(|part| part.parse().ok())
        .collect();
    if numbers.len() != 3 || numbers[..] < MIN_SDK[..] {
        return Err(OLD_SDK.into());
    }
    Ok(package.join("sdk.mjs"))
}

async fn run(
    node: &Path,
    sdk: &Path,
    folder: &Path,
    id: &str,
    limit: Duration,
) -> Result<Vec<u8>, String> {
    let sdk = reqwest::Url::from_file_path(sdk).map_err(|()| UNREADABLE)?;
    let mut child = Command::new(node)
        .args([
            "--max-old-space-size=512",
            "--input-type=module",
            "--eval",
            SCRIPT,
            "--",
        ])
        .arg(sdk.as_str())
        .arg(id)
        .arg(folder)
        // Not in the project, so that nothing there can influence it.
        .current_dir("/")
        // Without git, the SDK can't look for the chat in other worktrees of the project.
        .env("PATH", "")
        .env_remove("NODE_OPTIONS")
        .env_remove("NODE_PATH")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .map_err(|_| NEEDS_SDK)?;
    let stdout = child.stdout.take().ok_or(UNREADABLE)?;
    let answer = async {
        let mut output = Vec::new();
        stdout
            .take(MAX_OUTPUT + 1)
            .read_to_end(&mut output)
            .await
            .ok()?;
        if output.len() as u64 > MAX_OUTPUT {
            return None;
        }
        child.wait().await.ok()?.success().then_some(output)
    };
    // This also stops the program, because dropping it kills it.
    let answer = timeout(limit, answer)
        .await
        .map_err(|_| "Reading this chat took too long.")?;
    Ok(answer.ok_or(UNREADABLE)?)
}

/// Checks that this is the right chat of the right folder, and keeps what people may see.
fn messages(output: &[u8], folder: &Path, id: &str) -> Result<Vec<Value>, String> {
    let answer: Value = serde_json::from_slice(output).map_err(|_| UNREADABLE)?;
    let here = answer["cwd"]
        .as_str()
        .and_then(|cwd| Path::new(cwd).canonicalize().ok());
    if answer["id"] != id || here.as_deref() != Some(folder) {
        return Err(UNREADABLE.into());
    }
    let mut kept = super::live::RecentLines::default();
    // Validate the whole response, even after filling both display budgets.
    for row in answer["rows"].as_array().ok_or(UNREADABLE)?.iter().rev() {
        if row["id"] != id {
            return Err(UNREADABLE.into());
        }
        let role = match (row["type"].as_str(), row["origin"].as_str()) {
            _ if row["hidden"] != false => continue,
            (Some("user"), Some("human")) => "user",
            (Some("assistant"), _) => "agent",
            _ => continue,
        };
        let texts = row["texts"].as_array().ok_or(UNREADABLE)?;
        if role == "agent" && kept.wants_tools() {
            for name in row["tools"].as_array().into_iter().flatten().rev()
                .filter_map(Value::as_str).filter_map(super::live::tool_name)
            {
                kept.tool(json!({"role":"tool","text":name,"status":"called"}));
                if !kept.wants_tools() { break; }
            }
        }
        if kept.wants_messages() {
            let texts = texts.iter().filter_map(Value::as_str)
                .filter(|text| role == "agent" || !is_added(text));
            let text = texts.collect::<Vec<_>>().join("\n\n");
            kept.message(role, text.trim());
        }
    }
    Ok(kept.finish())
}

/// Whether Claude Code added this text to what the person typed, such as a command's output.
fn is_added(text: &str) -> bool {
    const TAGS: [&str; 6] = [
        "system-reminder",
        "command-",
        "local-command-",
        "bash-",
        "task-notification",
        "channel ",
    ];
    let text = text.trim_start();
    text.strip_prefix('<').is_some_and(|rest| TAGS.iter().any(|tag| rest.starts_with(tag)))
        // A reminder can also follow the typed text. Then nothing of it is shown.
        || text.contains("<system-reminder>")
}

#[cfg(test)]
mod tests {
    use super::*;

    const MAX_MESSAGES: usize = 64;
    const MAX_CHARS: usize = 8192;
    const ID: &str = "11111111-1111-4111-8111-111111111111";

    fn row(kind: &str, origin: Option<&str>, text: &str) -> Value {
        json!({ "type": kind, "id": ID, "origin": origin, "hidden": false, "texts": [text] })
    }

    fn answer(folder: &Path, rows: Vec<Value>) -> Vec<u8> {
        json!({ "id": ID, "cwd": folder, "rows": rows })
            .to_string()
            .into_bytes()
    }

    fn here() -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().canonicalize().unwrap();
        (dir, folder)
    }

    #[test]
    fn only_assistant_tool_names_are_kept() {
        let (_dir, folder) = here();
        let mut assistant = row("assistant", None, "");
        assistant["tools"] = json!(["Read", "Bash private"]);
        let mut user = row("user", Some("human"), "");
        user["tools"] = json!(["ignore"]);
        assert_eq!(messages(&answer(&folder, vec![assistant, user]), &folder, ID).unwrap(),
            vec![json!({"role":"tool","text":"Read","status":"called"})]);
    }

    #[test]
    fn only_typed_text_and_answers_are_shown_in_order() {
        let (_dir, folder) = here();
        let human = Some("human");
        let mut hidden = row("user", human, "HIDDEN summary");
        hidden["hidden"] = json!(true);
        let mut unmarked = row("assistant", None, "HIDDEN unmarked");
        unmarked.as_object_mut().unwrap().remove("hidden");
        let mut mixed = row("user", human, "second");
        mixed["texts"] = json!([
            "second",
            "<system-reminder>HIDDEN</system-reminder>",
            "part"
        ]);
        let rows = vec![
            row("user", human, " first "),
            row("assistant", None, "answer <system-reminder>"),
            row("user", None, "HIDDEN unknown writer"),
            row("user", Some("channel"), "HIDDEN channel"),
            row("user", Some("task-notification"), "HIDDEN notice"),
            row("user", human, "<command-name>/cost</command-name>HIDDEN"),
            row(
                "user",
                human,
                "\n<local-command-stdout>HIDDEN</local-command-stdout>",
            ),
            row(
                "user",
                human,
                "text <system-reminder>HIDDEN</system-reminder>",
            ),
            row("system", human, "HIDDEN system"),
            hidden,
            unmarked,
            mixed,
            row("user", human, "<b>third</b>"),
        ];
        let expected = [
            json!({ "role": "user", "text": "first" }),
            json!({ "role": "agent", "text": "answer <system-reminder>" }),
            json!({ "role": "user", "text": "second\n\npart" }),
            json!({ "role": "user", "text": "<b>third</b>" }),
        ];
        assert_eq!(
            messages(&answer(&folder, rows), &folder, ID).unwrap(),
            expected
        );
    }

    #[test]
    fn text_and_tools_have_separate_limits_and_still_validate_older_rows() {
        let (_dir, folder) = here();
        let mut rows: Vec<_> = (0..70).map(|n| {
            let mut assistant = row("assistant", None, &format!("answer{n}"));
            assistant["tools"] = json!([format!("tool{n}")]);
            assistant
        }).collect();
        let lines = messages(&answer(&folder, rows.clone()), &folder, ID).unwrap();
        assert_eq!(lines.len(), 128);
        for (n, pair) in lines.as_chunks::<2>().0.iter().enumerate() {
            assert_eq!(pair[0]["text"], format!("answer{}", n + 6));
            assert_eq!(pair[1]["text"], format!("tool{}", n + 6));
        }
        rows[0]["id"] = json!("foreign");
        assert_eq!(messages(&answer(&folder, rows), &folder, ID).unwrap_err(), UNREADABLE);
    }

    #[test]
    fn the_newest_messages_are_kept_and_long_ones_cut() {
        let (_dir, folder) = here();
        let mut rows: Vec<_> = (0..70)
            .map(|n| row("assistant", None, &format!("answer {n}")))
            .collect();
        rows.push(row("user", Some("human"), &"é".repeat(MAX_CHARS + 5)));
        let found = messages(&answer(&folder, rows), &folder, ID).unwrap();
        assert_eq!(found.len(), MAX_MESSAGES);
        assert_eq!(found[0]["text"], "answer 7");
        assert_eq!(
            found[63]["text"].as_str().unwrap().chars().count(),
            MAX_CHARS
        );
    }

    #[test]
    fn another_chat_or_folder_and_broken_answers_are_refused() {
        let (_dir, folder) = here();
        let inside = folder.join("inside");
        std::fs::create_dir(&inside).unwrap();
        let mut foreign = row("assistant", None, "private");
        foreign["id"] = json!("22222222-2222-4222-8222-222222222222");
        let good = row("assistant", None, "private");
        let answers = [
            answer(&inside, vec![good.clone()]),
            answer(&folder.join("gone"), vec![good.clone()]),
            answer(&folder, vec![good, foreign]),
            br#"{"rows":[]}"#.to_vec(),
            json!({ "id": ID, "cwd": folder }).to_string().into_bytes(),
            b"private".to_vec(),
        ];
        for answer in answers {
            assert_eq!(messages(&answer, &folder, ID).unwrap_err(), UNREADABLE);
        }
        assert!(messages(&answer(&folder, vec![]), &folder, "other").is_err());
    }

    /// A package like the installed one, with this version and this SDK.
    fn install(root: &Path, version: &str, sdk: &str) -> PathBuf {
        let adapter = root.join("node_modules/@agentclientprotocol/claude-agent-acp");
        let package = adapter.join("node_modules/@anthropic-ai/claude-agent-sdk");
        std::fs::create_dir_all(&package).unwrap();
        std::fs::create_dir_all(adapter.join("dist")).unwrap();
        std::fs::write(adapter.join("dist/index.js"), "").unwrap();
        std::fs::write(package.join("sdk.mjs"), sdk).unwrap();
        let about = json!({ "name": "@anthropic-ai/claude-agent-sdk", "version": version });
        std::fs::write(package.join("package.json"), about.to_string()).unwrap();
        adapter.join("dist/index.js")
    }

    #[test]
    fn a_missing_or_old_sdk_gives_a_hint() {
        let (_dir, folder) = here();
        assert_eq!(find_sdk(&folder.join("none")).unwrap_err(), NEEDS_SDK);
        for version in ["0.3.354", "0.2.999", "0.3", "private", "0.3.355-beta"] {
            assert_eq!(
                find_sdk(&install(&folder, version, "")).unwrap_err(),
                OLD_SDK,
                "{version}"
            );
        }
        for version in ["0.3.355", "0.4.0", "1.0.0"] {
            assert!(
                find_sdk(&install(&folder, version, ""))
                    .unwrap()
                    .ends_with("sdk.mjs")
            );
        }
    }

    /// Runs the real script with a made-up SDK. Skipped without Node.js.
    #[tokio::test]
    async fn the_script_is_limited_and_drops_tools_and_thinking() {
        let Some(node) = find_in_path("node") else {
            return;
        };
        let (_dir, folder) = here();
        let run = async |body: &str, limit| {
            let sdk = format!(
                "export const getSessionInfo = async (sessionId, {{ dir }}) => ({{ sessionId, cwd: dir }});\nexport const getSessionMessages = async (session_id) => {{ {body} }};"
            );
            let sdk = find_sdk(&install(&folder, "0.3.355", &sdk)).unwrap();
            run(&node, &sdk, &folder, ID, limit).await
        };
        let output = run(r#"
            if (process.env.PATH || process.cwd() !== new URL("/", import.meta.url).pathname) throw 1;
            const say = (type, content, more) => ({ type, session_id, message: { content }, ...more });
            return [
              say("user", "question", { origin: { kind: "human" } }),
              say("user", "HIDDEN", { origin: { kind: "human" }, is_meta: true }),
              say("user", "HIDDEN", { origin: { kind: "human" }, isCompactSummary: true }),
              say("assistant", [{ type: "text", text: "HIDDEN" }], { parent_tool_use_id: "t" }),
              say("assistant", [{ type: "thinking", thinking: "HIDDEN" }, { type: "text", text: "answer" }]),
              say("assistant", [{ type: "tool_use", input: "HIDDEN" }]),
              say("user", [{ type: "tool_result", content: "HIDDEN" }], { origin: { kind: "human" } }),
              { type: "user", session_id },
            ];"#, LIMIT).await.unwrap();
        let expected = [
            json!({ "role": "user", "text": "question" }),
            json!({ "role": "agent", "text": "answer" }),
        ];
        assert_eq!(messages(&output, &folder, ID).unwrap(), expected);

        let burst = run(r#"
            return [
              { type: "user", session_id, origin: { kind: "human" }, message: { content: "start" } },
              ...Array.from({length: 1100}, (_, n) => ({
                type: "assistant", session_id,
                message: { content: [{ type: "tool_use", name: "tool" + n, input: "HIDDEN" }] }
              }))
            ];"#, LIMIT).await.unwrap();
        let lines = messages(&burst, &folder, ID).unwrap();
        assert_eq!(lines.len(), 65);
        assert_eq!(lines[0]["text"], "start");
        assert_eq!(lines[1]["text"], "tool1036");
        assert_eq!(lines[64]["text"], "tool1099");
        assert!(!String::from_utf8_lossy(&burst).contains("HIDDEN"));

        let huge = r#"return Array(5000).fill({ type: "assistant", session_id, message: { content: "x".repeat(30000) } });"#;
        assert!(run(huge, LIMIT).await.unwrap().len() < 3_000_000);
        assert_eq!(
            run("throw new Error('private')", LIMIT).await.unwrap_err(),
            UNREADABLE
        );
        let start = std::time::Instant::now();
        let stuck = run(
            "setInterval(() => {}, 1000); await new Promise(() => {});",
            Duration::from_millis(500),
        )
        .await;
        assert!(stuck.unwrap_err().contains("too long") && start.elapsed() < LIMIT);
    }
}
