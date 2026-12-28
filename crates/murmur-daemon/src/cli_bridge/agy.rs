//! Antigravity's print protocol emits newline-delimited events. Only the
//! current conversation's public answer deltas and successful result are text.
use std::io;

use murmur_core::SwarmTokenKind;
use serde_json::Value;
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, BufReader};

pub(super) const MAX_OUTPUT: usize = 1024 * 1024;

fn invalid() -> io::Error {
    // Diagnostics and malformed records may contain prompts or tool input.
    io::Error::new(io::ErrorKind::InvalidData, "invalid or incomplete Antigravity stream")
}

fn oversized() -> io::Error {
    io::Error::other("Antigravity output exceeds 1 MiB")
}

fn public(row: &Value) -> bool {
    !["private", "hidden", "internal", "sensitive", "redacted", "is_private", "is_hidden",
        "isPrivate", "isHidden", "suppressOutput", "suppress_output"]
        .iter().any(|key| row[*key] == true)
        && row["visibility"].as_str().is_none_or(|s| matches!(s, "public" | "visible"))
        && row["role"].as_str().is_none_or(|s| matches!(s, "assistant" | "agent"))
        && row["phase"].as_str().is_none_or(|s| matches!(s, "commentary" | "final_answer" | "finalAnswer"))
}

pub(super) async fn read(
    stdout: impl AsyncRead + Unpin,
    content: &mut String,
    mut emit: impl FnMut(SwarmTokenKind, &str),
) -> io::Result<()> {
    let mut reader = BufReader::new(stdout);
    let mut line = Vec::new();
    let mut conversation = None::<String>;
    let mut step = None;
    let mut emitted = 0usize;
    let mut finished = false;
    loop {
        // Bound each protocol record before buffering. The CLI repeats the
        // answer in its final envelope, so cap decoded text separately.
        line.clear();
        let n = (&mut reader).take(MAX_OUTPUT as u64 + 1).read_until(b'\n', &mut line).await?;
        if n == 0 { break; }
        if n > MAX_OUTPUT { return Err(oversized()); }
        if line.iter().all(u8::is_ascii_whitespace) { continue; }
        let event: Value = serde_json::from_slice(&line).map_err(|_| invalid())?;
        let kind = event["event"].as_str().ok_or_else(invalid)?;
        let row = match kind {
            "init" => &event,
            "step_update" if event["step_update"]["step_type"] == "agent_response" => &event["step_update"],
            "result" => &event["result"],
            "error" => return Err(invalid()),
            _ => continue,
        };
        if !public(&event) || !public(row) {
            if kind == "step_update" { continue; }
            return Err(invalid());
        }
        let id = row["conversation_id"].as_str().filter(|s| !s.is_empty()).ok_or_else(invalid)?;
        if finished || conversation.as_deref().is_some_and(|current| current != id) {
            return Err(invalid());
        }
        conversation.get_or_insert_with(|| id.to_owned());
        if kind == "init" { continue; }
        if kind == "result" {
            if row["status"] != "SUCCESS" { return Err(invalid()); }
            let answer = row["response"].as_str().ok_or_else(invalid)?;
            if answer.len() > MAX_OUTPUT { return Err(oversized()); }
            // Final-only sessions and missing suffixes can still be displayed.
            // A correction replaces the returned answer without replaying it.
            if let Some(suffix) = answer.strip_prefix(content.as_str()).filter(|s| !s.is_empty()) {
                if emitted + suffix.len() > MAX_OUTPUT { return Err(oversized()); }
                emit(SwarmTokenKind::Output, suffix);
            }
            answer.clone_into(content);
            finished = true;
            continue;
        }
        if !matches!(row["state"].as_str(), Some("ACTIVE" | "DONE")) { continue; }
        let Some(text) = row["text_delta"].as_str().filter(|s| !s.is_empty()) else { continue };
        let index = row["step_index"].as_u64().ok_or_else(invalid)?;
        if step != Some(index) {
            step = Some(index);
            content.clear();
        }
        emitted += text.len();
        if emitted > MAX_OUTPUT { return Err(oversized()); }
        content.push_str(text);
        emit(SwarmTokenKind::Output, text);
    }
    if !finished && conversation.is_some() { return Err(invalid()); }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use tokio::io::AsyncWriteExt;

    fn step(index: u64, state: &str, text: &str) -> Value {
        json!({"event":"step_update","step_update":{"conversation_id":"c","step_index":index,
            "state":state,"step_type":"agent_response","text_delta":text}})
    }

    fn result(answer: &str) -> Value {
        json!({"event":"result","result":{"conversation_id":"c","status":"SUCCESS","response":answer}})
    }

    async fn parse(frames: &[Value]) -> (Vec<String>, String) {
        let bytes = frames.iter().map(Value::to_string).collect::<Vec<_>>().join("\n");
        let mut chunks = Vec::new();
        let mut answer = String::new();
        read(bytes.as_bytes(), &mut answer, |kind, chunk| {
            assert_eq!(kind, SwarmTokenKind::Output);
            chunks.push(chunk.to_owned());
        }).await.unwrap();
        (chunks, answer)
    }

    #[tokio::test]
    async fn split_utf8_and_deltas_arrive_before_result_or_eof() {
        let (reader, mut writer) = tokio::io::duplex(32);
        let (sent, mut received) = tokio::sync::mpsc::unbounded_channel();
        let mut content = String::new();
        let reading = read(reader, &mut content, move |kind, text| {
            assert_eq!(kind, SwarmTokenKind::Output);
            sent.send(text.to_string()).unwrap();
        });
        let writing = async {
            let first = format!("{}\n", step(2,"ACTIVE","Café"));
            let split = first.find('é').unwrap() + 1;
            writer.write_all(&first.as_bytes()[..split]).await.unwrap();
            assert!(received.try_recv().is_err());
            writer.write_all(&first.as_bytes()[split..]).await.unwrap();
            assert_eq!(received.recv().await.as_deref(), Some("Café"));
            writer.write_all(format!("{}\n",step(2,"DONE","!")).as_bytes()).await.unwrap();
            assert_eq!(received.recv().await.as_deref(), Some("!"));
            writer.write_all(result("Café!").to_string().as_bytes()).await.unwrap();
            writer.shutdown().await.unwrap();
            assert!(received.recv().await.is_none());
        };
        tokio::time::timeout(std::time::Duration::from_secs(2), async {
            let (outcome, ()) = tokio::join!(reading, writing);
            outcome.unwrap();
        }).await.unwrap();
        assert_eq!(content,"Café!");
    }

    #[tokio::test]
    async fn only_public_agent_responses_in_the_same_session_reach_swarm() {
        let mut frames = vec![
            json!({"event":"init","conversation_id":"c","init":{"prompt":"private"}}),
            json!({"event":"future","message":"private","text_delta":"private"}),
        ];
        for kind in ["system_message","user_input","thinking","tool_call","tool_result","unknown"] {
            let mut row = step(2,"DONE","private");
            row["step_update"]["step_type"] = json!(kind);
            frames.push(row);
        }
        for (field,value) in [("private",json!(true)),("visibility",json!("hidden")),
            ("role",json!("user")),("phase",json!("analysis")),("hidden",json!(true))] {
            let mut row = step(3,"DONE","private");
            row["step_update"][field] = value;
            frames.push(row);
        }
        frames.extend([step(4,"DONE","Update"),step(5,"ACTIVE","Final"),result("Final answer")]);
        let (chunks, answer) = parse(&frames).await;
        assert_eq!(chunks,["Update","Final"," answer"]);
        assert_eq!(answer,"Final answer");
    }

    #[tokio::test]
    async fn final_only_and_revised_answers_never_replay_the_stream() {
        let (chunks,answer) = parse(&[result("First\nSecond")]).await;
        assert_eq!(chunks,["First\nSecond"]);
        assert_eq!(answer,"First\nSecond");
        let (chunks,answer) = parse(&[step(1,"ACTIVE","Original"),result("Revised")]).await;
        assert_eq!(chunks,["Original"]);
        assert_eq!(answer,"Revised");
    }

    #[tokio::test]
    async fn malformed_incomplete_foreign_or_failed_records_never_echo_raw_text() {
        for bytes in [
            b"\xff".as_slice(), b"\xc3", b"raw private text", b"{broken",
            br#"{"event":"init","conversation_id":"c"}"#,
            br#"{"event":"result","result":{"conversation_id":"c","status":"ERROR","response":"private"}}"#,
            br#"{"event":"init","conversation_id":"c"}
{"event":"result","result":{"conversation_id":"other","status":"SUCCESS","response":"private"}}"#,
        ] {
            let error = read(bytes,&mut String::new(),|_,_|panic!("unexpected output")).await.unwrap_err();
            assert_eq!(error.kind(),io::ErrorKind::InvalidData);
            assert!(!error.to_string().contains("private"));
        }
    }

    #[tokio::test]
    async fn total_output_limit_also_covers_multiple_steps() {
        let chunk = "x".repeat(MAX_OUTPUT/2+1);
        let input = format!("{}\n{}\n",step(1,"ACTIVE",&chunk),step(2,"ACTIVE",&chunk));
        let mut emitted = 0;
        let error = read(input.as_bytes(), &mut String::new(), |_,_|emitted+=1).await.unwrap_err();
        assert_eq!(emitted,1);
        assert!(error.to_string().contains("exceeds"));
    }
}
