//! An answer that breaks off must not reach the client looking finished.
use super::*;

const ANTHROPIC: &str = "data: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"half\"}}\n\n";
const ANTHROPIC_END: &str = "data: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\"},\"usage\":{\"output_tokens\":3}}\n\n";
const ANTHROPIC_LIMIT: &str = "data: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"max_tokens\"}}\n\n";
const GEMINI: &str = "data: {\"candidates\":[{\"content\":{\"parts\":[{\"text\":\"half\"}]}}]}\n\n";
const GEMINI_END: &str = "data: {\"candidates\":[{\"content\":{\"parts\":[{\"text\":\".\"}]},\"finishReason\":\"STOP\"}]}\n\n";
const GEMINI_LIMIT: &str = "data: {\"candidates\":[{\"content\":{\"parts\":[{\"text\":\".\"}]},\"finishReason\":\"MAX_TOKENS\"}]}\n\n";
const OPENAI: &str = "data: {\"choices\":[{\"delta\":{\"content\":\"half\"}}]}\n\n";
const OPENAI_END: &str = "data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n";
const DONE: &str = "data: [DONE]\n\n";
/// The connection fails here instead of closing.
const RESET: &str = "reset";

/// What a client gets on `path` when the provider sends exactly these parts.
async fn relay(protocol: murmur_core::RemoteProtocol, path: &str, parts: &'static [&'static str]) -> (String, bool) {
    let dir = tempfile::tempdir().unwrap();
    let provider = Router::new().fallback(move || async move {
        let stream = futures_util::stream::iter(parts.iter().map(|part| match *part {
            RESET => Err(std::io::Error::other("reset")),
            part => Ok(part),
        }))
        .then(|part| async {
            // Lets the parts before a reset leave first.
            tokio::time::sleep(Duration::from_millis(20)).await;
            part
        });
        Response::builder().header(header::CONTENT_TYPE, "text/event-stream").body(Body::from_stream(stream)).unwrap()
    });
    let (url, _provider) = spawn_axum(provider).await;
    let state = build_test_daemon(closed_local_url(), closed_local_url(), closed_local_url(), dir.path().join("secrets.env"));
    state.upsert_remote_node(murmur_core::RemoteNode {
        name: "far".into(), url, ephemeral: true, api_key_env: None, protocol,
    });
    let (daemon, _daemon) = spawn_axum(build_router(state)).await;
    let mut response = reqwest::Client::new()
        .post(format!("{daemon}{path}"))
        .header("x-api-key", "test")
        .json(&json!({ "model": "far/m", "stream": true, "max_tokens": 9,
            "messages": [{ "role": "user", "content": "Hi" }] }))
        .send().await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let mut text = String::new();
    loop {
        match response.chunk().await {
            Ok(Some(chunk)) => text.push_str(&String::from_utf8_lossy(&chunk)),
            Ok(None) => return (text, true),
            Err(_) => return (text, false),
        }
    }
}

#[tokio::test]
async fn a_translated_answer_that_breaks_off_is_not_given_an_ending() {
    use murmur_core::RemoteProtocol::{Anthropic, Gemini, OpenAi};
    let (chat, messages) = ("/v1/chat/completions", "/v1/messages");
    let cases: [(_, _, &'static [&'static str]); 6] = [
        (Anthropic, chat, &[ANTHROPIC]),
        (Anthropic, chat, &[ANTHROPIC, RESET]),
        (Gemini, chat, &[GEMINI]),
        (Gemini, chat, &[GEMINI, RESET]),
        (OpenAi, messages, &[OPENAI]),
        (OpenAi, messages, &[OPENAI, RESET]),
    ];
    for (protocol, path, parts) in cases {
        let (text, finished) = relay(protocol, path, parts).await;
        let case = format!("{protocol:?} {parts:?}: {text}");
        assert!(text.contains("half"), "what did arrive is passed on. {case}");
        assert!(!finished, "the client can tell. {case}");
        assert!(!text.contains("[DONE]") && !text.contains("message_stop"), "{case}");
    }
}

#[tokio::test]
async fn a_translated_answer_that_ends_keeps_its_ending() {
    use murmur_core::RemoteProtocol::{Anthropic, Gemini, OpenAi};
    let (chat, messages) = ("/v1/chat/completions", "/v1/messages");
    let cases: [(_, _, &'static [&'static str], &str); 9] = [
        (Anthropic, chat, &[ANTHROPIC, ANTHROPIC_END], "\"finish_reason\":\"stop\""),
        (Anthropic, chat, &[ANTHROPIC, ANTHROPIC_LIMIT], "\"finish_reason\":\"length\""),
        (Anthropic, chat, &[ANTHROPIC, ANTHROPIC_END, RESET], "[DONE]"),
        (Gemini, chat, &[GEMINI, GEMINI_END], "\"finish_reason\":\"stop\""),
        (Gemini, chat, &[GEMINI, GEMINI_LIMIT], "\"finish_reason\":\"length\""),
        (OpenAi, messages, &[OPENAI, OPENAI_END, DONE], "message_stop"),
        // Some servers send only one of the two.
        (OpenAi, messages, &[OPENAI, OPENAI_END], "message_stop"),
        (OpenAi, messages, &[OPENAI, DONE], "message_stop"),
        (OpenAi, messages, &[OPENAI, "data: [DONE]"], "message_stop"),
    ];
    for (protocol, path, parts, ending) in cases {
        let (text, finished) = relay(protocol, path, parts).await;
        assert!(finished && text.contains("half") && text.contains(ending), "{protocol:?} {parts:?}: {text}");
    }
}
