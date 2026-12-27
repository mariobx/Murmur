//! Native asynchronous questions are ordinary public Codex turn items. Only
//! correlate replies with a preceding question from the same turn.
use super::{Value, user_text, visible};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};

const OPEN: &str = "<send_user_message_question_reply>";
const CLOSE: &str = "</send_user_message_question_reply>";
pub(super) const STALE: &str =
    "This question is no longer available. Refresh the active Codex chat.";

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Question<'a> {
    question_item_id: String,
    title: &'a str,
    options: Option<&'a [Value]>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct Reply {
    question_item_id: String,
    pub question: String,
    pub answer: String,
}

pub(super) fn tagged(text: &str) -> bool {
    text.trim_start().starts_with(OPEN)
}

fn replies(text: &str) -> Option<Vec<Reply>> {
    let body = text.trim().strip_prefix(OPEN)?.strip_suffix(CLOSE)?;
    serde_json::from_str(body).ok()
}

pub(super) fn is_question(item: &Value) -> bool {
    item["type"] == "agentMessage"
        && item["delivery"] == "async"
        && item["questions"]
            .as_array()
            .is_some_and(|rows| !rows.is_empty())
}

fn valid_text(s: &str) -> bool {
    !s.trim().is_empty() && s.chars().count() <= 8192
}

fn question<'a>(id: &str, index: usize, data: &'a Value) -> Option<Question<'a>> {
    if !visible(data) {
        return None;
    }
    let title = data["title"].as_str().filter(|s| valid_text(s))?;
    let options = match data.get("options")? {
        Value::Null => None,
        Value::Array(values) if values.iter().all(|v| v.as_str().is_some_and(valid_text)) => {
            Some(values.as_slice())
        }
        _ => return None,
    };
    let question_item_id = serde_json::to_string(&("request_user_input_async", id, index)).ok()?;
    Some(Question {
        question_item_id,
        title,
        options,
    })
}

#[derive(Default)]
pub(super) struct Questions<'a> {
    pub pending: Vec<Question<'a>>,
    pub answered: HashMap<usize, Vec<Reply>>,
}

pub(super) fn collect(turn: &Value) -> Questions<'_> {
    let mut result = Questions::default();
    let Some(items) = turn["items"].as_array() else {
        return result;
    };
    let mut calls = HashMap::new();
    for item in items.iter().filter(|item| is_question(item)) {
        if let Some(id) = item["id"].as_str() {
            *calls.entry(id).or_insert(0usize) += 1;
        }
    }
    if calls.is_empty() {
        return result;
    }
    for (position, item) in items.iter().enumerate() {
        if is_question(item) && visible(item) {
            let Some(id) = item["id"].as_str() else {
                continue;
            };
            let Some(suffix) = id.strip_prefix("call_") else {
                continue;
            };
            if suffix.is_empty()
                || id.len() > 256
                || calls.get(id) != Some(&1)
                || !suffix
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
            {
                continue;
            }
            let Some(rows) = item["questions"].as_array() else {
                continue;
            };
            // Index the original rows, including any suppressed or invalid questions.
            result.pending.extend(
                rows.iter()
                    .enumerate()
                    .filter_map(|(i, row)| question(id, i, row)),
            );
        } else if item["type"] == "userMessage" && !result.pending.is_empty() {
            let Some(replies) = replies(&user_text(&item["content"])) else {
                continue;
            };
            for reply in replies {
                let Some(index) = result
                    .pending
                    .iter()
                    .position(|q| q.question_item_id == reply.question_item_id)
                else {
                    continue;
                };
                let row = result.pending.remove(index);
                if visible(item) && row.title == reply.question && !reply.answer.trim().is_empty() {
                    result.answered.entry(position).or_default().push(reply);
                }
            }
        }
    }
    result
}

pub(super) fn pending(turn: &Value) -> Vec<Question<'_>> {
    if turn["status"] == "inProgress" && turn["id"].as_str().is_some_and(|id| !id.trim().is_empty())
    {
        collect(turn).pending
    } else {
        Vec::new()
    }
}

pub(super) fn validate(turn: &Value, text: &str) -> Result<(), &'static str> {
    let replies = replies(text).filter(|rows| !rows.is_empty()).ok_or(STALE)?;
    let pending = pending(turn);
    let mut seen = HashSet::new();
    for reply in replies {
        if reply.answer.trim().is_empty()
            || !pending
                .iter()
                .any(|q| q.question_item_id == reply.question_item_id && q.title == reply.question)
            || !seen.insert(reply.question_item_id)
        {
            return Err(STALE);
        }
    }
    Ok(())
}
