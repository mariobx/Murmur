#![forbid(unsafe_code)]

use std::collections::BTreeMap;
use std::collections::hash_map::RandomState;
use std::hash::{BuildHasher, Hasher};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use murmur_core::{BackendKind, SwarmEvent, LlmSpanRecord};
use serde_json::{Map, Value, json};
use tokio::sync::mpsc;
use tracing::debug;

const MAX_INPUT_MESSAGES: usize = 64;
const MAX_MESSAGE_CONTENT_BYTES: usize = 32 * 1024;
const MAX_IO_VALUE_BYTES: usize = 8 * 1024;
const MAX_STREAM_CONTENT_BYTES: usize = 256 * 1024;
const MAX_STREAM_REASONING_BYTES: usize = 128 * 1024;
const MAX_NON_STREAM_BODY_BYTES: usize = 512 * 1024;
const EXPORT_TIMEOUT_SECS: u64 = 2;

static ID_COUNTER: AtomicU64 = AtomicU64::new(1);

fn now_unix_nanos() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos()
        .min(u64::MAX as u128) as u64
}

fn next_random_u64(salt: u64) -> u64 {
    let mut hasher = RandomState::new().build_hasher();
    let seq = ID_COUNTER.fetch_add(1, Ordering::Relaxed);
    hasher.write_u64(now_unix_nanos());
    hasher.write_u64(seq);
    hasher.write_u64(salt);
    let val = hasher.finish();
    if val == 0 {
        seq.wrapping_mul(0x9E37_79B9_7F4A_7C15).max(1)
    } else {
        val
    }
}

pub(crate) fn generate_trace_id() -> [u8; 16] {
    let hi = next_random_u64(0x517c_c1b7_2722_0a95);
    let lo = next_random_u64(0x2545_f491_4f6c_dd1d);
    let mut id = [0u8; 16];
    id[..8].copy_from_slice(&hi.to_be_bytes());
    id[8..].copy_from_slice(&lo.to_be_bytes());
    id
}

pub(crate) fn generate_span_id() -> [u8; 8] {
    next_random_u64(0x9e37_79b9_7f4a_7c15).to_be_bytes()
}

pub(crate) fn hex_encode(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

fn hex_decode_fixed<const N: usize>(s: &str) -> Option<[u8; N]> {
    let trimmed = s.trim();
    if trimmed.len() != N * 2 {
        return None;
    }
    let mut out = [0u8; N];
    for (i, chunk) in trimmed.as_bytes().as_chunks::<2>().0.iter().enumerate() {
        let hi = hex_nibble(chunk[0])?;
        let lo = hex_nibble(chunk[1])?;
        out[i] = (hi << 4) | lo;
    }
    Some(out)
}

fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

/// Parses optional W3C `traceparent` (`00-<32hex>-<16hex>-<2hex>`) or custom
/// `x-trace-id` / `x-parent-span-id` headers so proxy spans link into parent agent traces.
pub fn parse_incoming_trace_context(
    traceparent: Option<&str>,
    x_trace_id: Option<&str>,
    x_parent_span_id: Option<&str>,
) -> Option<([u8; 16], Option<String>)> {
    if let Some(tp) = traceparent {
        let parts: Vec<&str> = tp.trim().split('-').collect();
        if parts.len() >= 3
            && let Some(tid) = hex_decode_fixed::<16>(parts[1])
        {
            let parent = hex_decode_fixed::<8>(parts[2]).map(|p| hex_encode(&p));
            return Some((tid, parent));
        }
    }
    if let Some(tid_str) = x_trace_id
        && let Some(tid) = hex_decode_fixed::<16>(tid_str)
    {
        let parent = x_parent_span_id
            .and_then(hex_decode_fixed::<8>)
            .map(|p| hex_encode(&p));
        return Some((tid, parent));
    }
    None
}

fn truncate_utf8(s: &str, max_bytes: usize) -> String {
    if s.len() <= max_bytes {
        return s.to_string();
    }
    let mut end = max_bytes;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    s[..end].to_string()
}

fn append_utf8_capped(buf: &mut String, piece: &str, max_bytes: usize) {
    if buf.len() >= max_bytes || piece.is_empty() {
        return;
    }
    let remaining = max_bytes - buf.len();
    if piece.len() <= remaining {
        buf.push_str(piece);
    } else {
        let mut end = remaining;
        while end > 0 && !piece.is_char_boundary(end) {
            end -= 1;
        }
        buf.push_str(&piece[..end]);
    }
}

pub(crate) fn split_inline_think(content: &str) -> (Option<String>, String) {
    if let Some(start) = content.find("<think>") {
        let after_open = &content[start + "<think>".len()..];
        if let Some(end_rel) = after_open.find("</think>") {
            let thought = after_open[..end_rel].trim();
            let before = content[..start].trim();
            let after = after_open[end_rel + "</think>".len()..].trim();
            let cleaned = match (before.is_empty(), after.is_empty()) {
                (true, true) => String::new(),
                (true, false) => after.to_string(),
                (false, true) => before.to_string(),
                (false, false) => format!("{before}\n\n{after}"),
            };
            if !thought.is_empty() {
                return (Some(thought.to_string()), cleaned);
            }
        }
    }
    (None, content.to_string())
}

fn content_value_to_string(value: &Value, max_bytes: usize) -> String {
    match value {
        Value::String(s) => truncate_utf8(s, max_bytes),
        Value::Array(parts) => {
            let mut out = String::new();
            for part in parts {
                if let Some(text) = part.get("text").and_then(Value::as_str) {
                    if !out.is_empty() {
                        append_utf8_capped(&mut out, "\n", max_bytes);
                    }
                    append_utf8_capped(&mut out, text, max_bytes);
                } else if part.get("type").and_then(Value::as_str) == Some("image_url") {
                    if !out.is_empty() {
                        append_utf8_capped(&mut out, "\n", max_bytes);
                    }
                    append_utf8_capped(&mut out, "[image]", max_bytes);
                }
            }
            out
        }
        Value::Null => String::new(),
        other => truncate_utf8(&other.to_string(), max_bytes),
    }
}

#[derive(Debug, Clone)]
struct CapturedToolCall {
    id: String,
    name: String,
    arguments: String,
}

#[derive(Debug, Clone)]
struct CapturedMessage {
    role: String,
    content: String,
    tool_call_id: Option<String>,
    tool_calls: Vec<CapturedToolCall>,
}

#[derive(Debug, Clone)]
enum SpanAttrValue {
    String(String),
    Int(i64),
    Bool(bool),
    Double(f64),
}

impl SpanAttrValue {
    fn to_json(&self) -> Value {
        match self {
            Self::String(s) => Value::String(s.clone()),
            Self::Int(i) => Value::from(*i),
            Self::Bool(b) => Value::from(*b),
            Self::Double(d) => Value::from(*d),
        }
    }
}

#[derive(Debug, Clone)]
struct SpanAttr {
    key: String,
    value: SpanAttrValue,
}

impl SpanAttr {
    fn string(key: impl Into<String>, value: impl Into<String>) -> Self {
        Self {
            key: key.into(),
            value: SpanAttrValue::String(value.into()),
        }
    }

    fn int(key: impl Into<String>, value: i64) -> Self {
        Self {
            key: key.into(),
            value: SpanAttrValue::Int(value),
        }
    }

    #[allow(dead_code)]
    fn bool(key: impl Into<String>, value: bool) -> Self {
        Self {
            key: key.into(),
            value: SpanAttrValue::Bool(value),
        }
    }

    #[allow(dead_code)]
    fn double(key: impl Into<String>, value: f64) -> Self {
        Self {
            key: key.into(),
            value: SpanAttrValue::Double(value),
        }
    }
}

#[derive(Debug, Default)]
struct TokenUsage {
    prompt: Option<i64>,
    completion: Option<i64>,
    reasoning: Option<i64>,
    total: Option<i64>,
}

impl TokenUsage {
    fn update_from_value(&mut self, usage: &Value) {
        if let Some(p) = usage
            .get("prompt_tokens")
            .or_else(|| usage.get("input_tokens"))
            .and_then(Value::as_i64)
        {
            self.prompt = Some(p);
        }
        if let Some(c) = usage
            .get("completion_tokens")
            .or_else(|| usage.get("output_tokens"))
            .and_then(Value::as_i64)
        {
            self.completion = Some(c);
        }
        if let Some(r) = usage
            .get("completion_tokens_details")
            .and_then(|d| d.get("reasoning_tokens"))
            .or_else(|| usage.get("reasoning_tokens"))
            .and_then(Value::as_i64)
        {
            self.reasoning = Some(r);
        }
        if let Some(t) = usage.get("total_tokens").and_then(Value::as_i64) {
            self.total = Some(t);
        }
    }
}

fn extract_tool_calls_from_array(arr: &[Value]) -> Vec<CapturedToolCall> {
    let mut out = Vec::new();
    for tc in arr {
        let id = tc
            .get("id")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let func = tc.get("function");
        let name = func
            .and_then(|f| f.get("name"))
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let arguments = func
            .and_then(|f| f.get("arguments"))
            .map(|v| match v {
                Value::String(s) => truncate_utf8(s, MAX_MESSAGE_CONTENT_BYTES),
                other => truncate_utf8(&other.to_string(), MAX_MESSAGE_CONTENT_BYTES),
            })
            .unwrap_or_default();
        out.push(CapturedToolCall {
            id,
            name,
            arguments,
        });
    }
    out
}

pub struct LlmTraceCollector {
    endpoint: Option<String>,
    project_name: String,
    client: reqwest::Client,
    trace_tx: Option<mpsc::Sender<LlmSpanRecord>>,
    trace_id: [u8; 16],
    span_id: [u8; 8],
    parent_span_id: Option<String>,
    span_name: &'static str,
    asked_model: String,
    target_model: String,
    node: String,
    provider: String,
    start_time_unix_nano: u64,
    start_instant: Instant,
    first_token_instant: Option<Instant>,
    stream_token_chunks: u64,
    upstream_decode_tps: Option<f64>,
    invocation_params: Option<String>,
    input_messages: Vec<CapturedMessage>,
    input_value: String,
    output_content: String,
    output_reasoning: String,
    output_tool_calls: BTreeMap<usize, CapturedToolCall>,
    output_role: String,
    raw_non_stream_body: Vec<u8>,
    raw_non_stream_truncated: bool,
    usage: TokenUsage,
    status_code: Option<u16>,
    error_message: Option<String>,
    emitted: bool,
}

impl LlmTraceCollector {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        endpoint: Option<String>,
        project_name: String,
        client: reqwest::Client,
        trace_tx: Option<mpsc::Sender<LlmSpanRecord>>,
        path: &str,
        asked_model: &str,
        target_model: &str,
        node: impl Into<String>,
        provider: impl Into<String>,
        parent_context: Option<([u8; 16], Option<String>)>,
        payload: &Map<String, Value>,
    ) -> Self {
        let span_name = if path == "/v1/completions" {
            "Completion"
        } else {
            "ChatCompletion"
        };

        let mut inv = Map::new();
        for key in ["temperature", "top_p", "max_tokens", "stream"] {
            if let Some(val) = payload.get(key) {
                inv.insert(key.to_string(), val.clone());
            }
        }
        let invocation_params = if inv.is_empty() {
            None
        } else {
            serde_json::to_string(&Value::Object(inv)).ok()
        };

        let mut input_messages = Vec::new();
        let mut input_value = String::new();

        if let Some(msgs) = payload.get("messages").and_then(Value::as_array) {
            let start_idx = msgs.len().saturating_sub(MAX_INPUT_MESSAGES);
            for msg in &msgs[start_idx..] {
                let role = msg
                    .get("role")
                    .and_then(Value::as_str)
                    .unwrap_or("user")
                    .to_string();
                let content = msg
                    .get("content")
                    .map(|v| content_value_to_string(v, MAX_MESSAGE_CONTENT_BYTES))
                    .unwrap_or_default();
                let tool_call_id = msg
                    .get("tool_call_id")
                    .and_then(Value::as_str)
                    .map(ToString::to_string);
                let tool_calls = msg
                    .get("tool_calls")
                    .and_then(Value::as_array)
                    .map(|arr| extract_tool_calls_from_array(arr))
                    .unwrap_or_default();
                if role == "user" && !content.is_empty() {
                    input_value = truncate_utf8(&content, MAX_IO_VALUE_BYTES);
                }
                input_messages.push(CapturedMessage {
                    role,
                    content,
                    tool_call_id,
                    tool_calls,
                });
            }
            if input_value.is_empty()
                && let Some(last) = input_messages.last()
            {
                input_value = truncate_utf8(&last.content, MAX_IO_VALUE_BYTES);
            }
        } else if let Some(prompt) = payload.get("prompt") {
            let text = content_value_to_string(prompt, MAX_MESSAGE_CONTENT_BYTES);
            input_value = truncate_utf8(&text, MAX_IO_VALUE_BYTES);
            input_messages.push(CapturedMessage {
                role: "user".to_string(),
                content: text,
                tool_call_id: None,
                tool_calls: Vec::new(),
            });
        }

        let (trace_id, parent_span_id) = match parent_context {
            Some((tid, parent)) => (tid, parent),
            None => (generate_trace_id(), None),
        };

        Self {
            endpoint,
            project_name,
            client,
            trace_tx,
            trace_id,
            span_id: generate_span_id(),
            parent_span_id,
            span_name,
            asked_model: asked_model.to_string(),
            target_model: target_model.to_string(),
            node: node.into(),
            provider: provider.into(),
            start_time_unix_nano: now_unix_nanos(),
            start_instant: Instant::now(),
            first_token_instant: None,
            stream_token_chunks: 0,
            upstream_decode_tps: None,
            invocation_params,
            input_messages,
            input_value,
            output_content: String::new(),
            output_reasoning: String::new(),
            output_tool_calls: BTreeMap::new(),
            output_role: "assistant".to_string(),
            raw_non_stream_body: Vec::new(),
            raw_non_stream_truncated: false,
            usage: TokenUsage::default(),
            status_code: None,
            error_message: None,
            emitted: false,
        }
    }

    pub fn trace_id_hex(&self) -> String {
        hex_encode(&self.trace_id)
    }

    pub fn span_id_hex(&self) -> String {
        hex_encode(&self.span_id)
    }

    pub fn set_status(&mut self, status_code: u16) {
        self.status_code = Some(status_code);
    }

    pub fn record_error(&mut self, status_code: Option<u16>, message: impl Into<String>) {
        if let Some(code) = status_code {
            self.status_code = Some(code);
        }
        self.error_message = Some(truncate_utf8(&message.into(), MAX_IO_VALUE_BYTES));
    }

    pub fn record_sse_json(&mut self, json: &Value) {
        if let Some(usage) = json.get("usage")
            && usage.is_object()
        {
            self.usage.update_from_value(usage);
        }
        if let Some(tps) = json
            .get("timings")
            .and_then(|t| t.get("predicted_per_second"))
            .and_then(Value::as_f64)
            .filter(|v| v.is_finite() && *v > 0.0)
        {
            self.upstream_decode_tps = Some(tps);
        }
        let Some(choice) = json
            .get("choices")
            .and_then(Value::as_array)
            .and_then(|arr| arr.first())
        else {
            return;
        };

        let mut saw_token = false;
        if let Some(delta) = choice.get("delta") {
            if let Some(role) = delta.get("role").and_then(Value::as_str)
                && !role.is_empty()
            {
                self.output_role = role.to_string();
            }
            if let Some(content) = delta.get("content").and_then(Value::as_str)
                && !content.is_empty()
            {
                saw_token = true;
                append_utf8_capped(&mut self.output_content, content, MAX_STREAM_CONTENT_BYTES);
            }
            if let Some(rc) = delta
                .get("reasoning_content")
                .and_then(Value::as_str)
                .or_else(|| delta.get("reasoning").and_then(Value::as_str))
                && !rc.is_empty()
            {
                saw_token = true;
                append_utf8_capped(
                    &mut self.output_reasoning,
                    rc,
                    MAX_STREAM_REASONING_BYTES,
                );
            }
            if let Some(tool_calls) = delta.get("tool_calls").and_then(Value::as_array) {
                for (pos, tc) in tool_calls.iter().enumerate() {
                    saw_token = true;
                    let idx = tc
                        .get("index")
                        .and_then(Value::as_u64)
                        .map(|i| i as usize)
                        .unwrap_or(pos);
                    let entry = self
                        .output_tool_calls
                        .entry(idx)
                        .or_insert_with(|| CapturedToolCall {
                            id: String::new(),
                            name: String::new(),
                            arguments: String::new(),
                        });
                    if let Some(id) = tc.get("id").and_then(Value::as_str)
                        && !id.is_empty()
                    {
                        entry.id = id.to_string();
                    }
                    if let Some(func) = tc.get("function") {
                        if let Some(name) = func.get("name").and_then(Value::as_str)
                            && !name.is_empty()
                        {
                            entry.name.push_str(name);
                        }
                        if let Some(args) = func.get("arguments").and_then(Value::as_str) {
                            append_utf8_capped(
                                &mut entry.arguments,
                                args,
                                MAX_MESSAGE_CONTENT_BYTES,
                            );
                        }
                    }
                }
            }
        } else if let Some(text) = choice.get("text").and_then(Value::as_str)
            && !text.is_empty()
        {
            saw_token = true;
            append_utf8_capped(&mut self.output_content, text, MAX_STREAM_CONTENT_BYTES);
        }

        if saw_token {
            if self.first_token_instant.is_none() {
                self.first_token_instant = Some(Instant::now());
            }
            self.stream_token_chunks = self.stream_token_chunks.saturating_add(1);
        }
    }

    pub fn record_non_stream_chunk(&mut self, chunk: &[u8]) {
        if self.raw_non_stream_truncated {
            return;
        }
        let remaining = MAX_NON_STREAM_BODY_BYTES.saturating_sub(self.raw_non_stream_body.len());
        if chunk.len() <= remaining {
            self.raw_non_stream_body.extend_from_slice(chunk);
        } else {
            self.raw_non_stream_body
                .extend_from_slice(&chunk[..remaining]);
            self.raw_non_stream_truncated = true;
        }
    }

    fn finalize_non_stream_body(&mut self) {
        if self.raw_non_stream_body.is_empty() || self.raw_non_stream_truncated {
            return;
        }
        let Ok(json) = serde_json::from_slice::<Value>(&self.raw_non_stream_body) else {
            return;
        };
        if let Some(usage) = json.get("usage")
            && usage.is_object()
        {
            self.usage.update_from_value(usage);
        }
        if let Some(tps) = json
            .get("timings")
            .and_then(|t| t.get("predicted_per_second"))
            .and_then(Value::as_f64)
            .filter(|v| v.is_finite() && *v > 0.0)
        {
            self.upstream_decode_tps = Some(tps);
        }
        let Some(choice) = json
            .get("choices")
            .and_then(Value::as_array)
            .and_then(|arr| arr.first())
        else {
            if let Some(err_msg) = json
                .get("error")
                .and_then(|e| e.get("message"))
                .and_then(Value::as_str)
            {
                self.error_message = Some(truncate_utf8(err_msg, MAX_IO_VALUE_BYTES));
            }
            return;
        };

        if let Some(msg) = choice.get("message") {
            if let Some(role) = msg.get("role").and_then(Value::as_str)
                && !role.is_empty()
            {
                self.output_role = role.to_string();
            }
            if let Some(content) = msg.get("content") {
                let text = content_value_to_string(content, MAX_STREAM_CONTENT_BYTES);
                if !text.is_empty() {
                    self.output_content = text;
                }
            }
            if let Some(rc) = msg
                .get("reasoning_content")
                .and_then(Value::as_str)
                .or_else(|| msg.get("reasoning").and_then(Value::as_str))
            {
                self.output_reasoning = truncate_utf8(rc, MAX_STREAM_REASONING_BYTES);
            }
            if let Some(tcs) = msg.get("tool_calls").and_then(Value::as_array) {
                for (idx, tc) in extract_tool_calls_from_array(tcs).into_iter().enumerate() {
                    self.output_tool_calls.insert(idx, tc);
                }
            }
        } else if let Some(text) = choice.get("text").and_then(Value::as_str) {
            self.output_content = truncate_utf8(text, MAX_STREAM_CONTENT_BYTES);
        }
    }

    fn build_attributes(&self) -> Vec<SpanAttr> {
        let mut attrs = vec![
            SpanAttr::string("openinference.span.kind", "LLM"),
            SpanAttr::string("llm.model_name", self.target_model.clone()),
            SpanAttr::string("llm.provider", self.provider.clone()),
            SpanAttr::string("local_ai.node", self.node.clone()),
            SpanAttr::string("local_ai.asked_model", self.asked_model.clone()),
            SpanAttr::string("local_ai.backend", self.provider.clone()),
        ];

        if let Some(code) = self.status_code {
            attrs.push(SpanAttr::int("http.status_code", i64::from(code)));
        }
        if let Some(ref params) = self.invocation_params {
            attrs.push(SpanAttr::string("llm.invocation_parameters", params.clone()));
        }
        if !self.input_value.is_empty() {
            attrs.push(SpanAttr::string("input.value", self.input_value.clone()));
        }

        let output_value = if !self.output_content.is_empty() {
            truncate_utf8(&self.output_content, MAX_IO_VALUE_BYTES)
        } else if !self.output_tool_calls.is_empty() {
            let summary: Vec<String> = self
                .output_tool_calls
                .values()
                .map(|tc| format!("{}({})", tc.name, tc.arguments))
                .collect();
            truncate_utf8(&summary.join("\n"), MAX_IO_VALUE_BYTES)
        } else if !self.output_reasoning.is_empty() {
            truncate_utf8(&self.output_reasoning, MAX_IO_VALUE_BYTES)
        } else {
            String::new()
        };
        if !output_value.is_empty() {
            attrs.push(SpanAttr::string("output.value", output_value));
        }

        for (i, msg) in self.input_messages.iter().enumerate() {
            attrs.push(SpanAttr::string(
                format!("llm.input_messages.{i}.message.role"),
                msg.role.clone(),
            ));
            if !msg.content.is_empty() {
                attrs.push(SpanAttr::string(
                    format!("llm.input_messages.{i}.message.content"),
                    msg.content.clone(),
                ));
            }
            if let Some(ref tcid) = msg.tool_call_id {
                attrs.push(SpanAttr::string(
                    format!("llm.input_messages.{i}.message.tool_call_id"),
                    tcid.clone(),
                ));
            }
            for (j, tc) in msg.tool_calls.iter().enumerate() {
                if !tc.id.is_empty() {
                    attrs.push(SpanAttr::string(
                        format!("llm.input_messages.{i}.message.tool_calls.{j}.tool_call.id"),
                        tc.id.clone(),
                    ));
                }
                if !tc.name.is_empty() {
                    attrs.push(SpanAttr::string(
                        format!(
                            "llm.input_messages.{i}.message.tool_calls.{j}.tool_call.function.name"
                        ),
                        tc.name.clone(),
                    ));
                }
                if !tc.arguments.is_empty() {
                    attrs.push(SpanAttr::string(
                        format!(
                            "llm.input_messages.{i}.message.tool_calls.{j}.tool_call.function.arguments"
                        ),
                        tc.arguments.clone(),
                    ));
                }
            }
        }

        if !self.output_content.is_empty() || !self.output_tool_calls.is_empty() {
            attrs.push(SpanAttr::string(
                "llm.output_messages.0.message.role",
                self.output_role.clone(),
            ));
            if !self.output_content.is_empty() {
                attrs.push(SpanAttr::string(
                    "llm.output_messages.0.message.content",
                    truncate_utf8(&self.output_content, MAX_MESSAGE_CONTENT_BYTES),
                ));
            }
            for (j, tc) in self.output_tool_calls.values().enumerate() {
                if !tc.id.is_empty() {
                    attrs.push(SpanAttr::string(
                        format!("llm.output_messages.0.message.tool_calls.{j}.tool_call.id"),
                        tc.id.clone(),
                    ));
                }
                if !tc.name.is_empty() {
                    attrs.push(SpanAttr::string(
                        format!(
                            "llm.output_messages.0.message.tool_calls.{j}.tool_call.function.name"
                        ),
                        tc.name.clone(),
                    ));
                }
                if !tc.arguments.is_empty() {
                    attrs.push(SpanAttr::string(
                        format!(
                            "llm.output_messages.0.message.tool_calls.{j}.tool_call.function.arguments"
                        ),
                        tc.arguments.clone(),
                    ));
                }
            }
        }

        if !self.output_reasoning.is_empty() {
            attrs.push(SpanAttr::string(
                "local_ai.reasoning_content",
                truncate_utf8(&self.output_reasoning, MAX_MESSAGE_CONTENT_BYTES),
            ));
        }

        if let Some(p) = self.usage.prompt {
            attrs.push(SpanAttr::int("llm.token_count.prompt", p));
        }
        if let Some(c) = self.usage.completion {
            attrs.push(SpanAttr::int("llm.token_count.completion", c));
        }
        if let Some(r) = self.usage.reasoning {
            attrs.push(SpanAttr::int(
                "llm.token_count.completion_details.reasoning",
                r,
            ));
        }
        if let Some(t) = self.usage.total {
            attrs.push(SpanAttr::int("llm.token_count.total", t));
        } else if let (Some(p), Some(c)) = (self.usage.prompt, self.usage.completion) {
            attrs.push(SpanAttr::int("llm.token_count.total", p.saturating_add(c)));
        }

        attrs
    }

    fn build_span_record(&self, end_time_unix_nano: u64, attrs: &[SpanAttr]) -> LlmSpanRecord {
        let started_at_ms = (self.start_time_unix_nano / 1_000_000) as i64;
        let ended_at_ms = (end_time_unix_nano / 1_000_000) as i64;
        let elapsed_ms = self.start_instant.elapsed().as_secs_f64() * 1000.0;
        let latency_ms = if elapsed_ms.is_finite() && elapsed_ms >= 0.0 {
            elapsed_ms
        } else {
            (ended_at_ms - started_at_ms).max(0) as f64
        };
        let ttft_ms = self.first_token_instant.map(|ft| {
            ft.saturating_duration_since(self.start_instant).as_secs_f64() * 1000.0
        });

        let prompt_tokens = self.usage.prompt.unwrap_or(0).max(0) as u64;
        let completion_tokens = self
            .usage
            .completion
            .map(|c| c.max(0) as u64)
            .unwrap_or_else(|| {
                if self.stream_token_chunks > 0 {
                    self.stream_token_chunks
                } else {
                    0
                }
            });
        let reasoning_tokens = self
            .usage
            .reasoning
            .map(|r| r.max(0) as u64)
            .unwrap_or_else(|| {
                if !self.output_reasoning.is_empty() {
                    let est = (self.output_reasoning.chars().count() as u64).div_ceil(4);
                    if completion_tokens > 0 {
                        est.min(completion_tokens)
                    } else {
                        est
                    }
                } else {
                    0
                }
            });
        let total_tokens = self
            .usage
            .total
            .map(|t| t.max(0) as u64)
            .unwrap_or_else(|| prompt_tokens.saturating_add(completion_tokens));

        let decode_tps = self.upstream_decode_tps.or_else(|| {
            let decode_secs = match self.first_token_instant {
                Some(ft) => ft.elapsed().as_secs_f64(),
                None => self.start_instant.elapsed().as_secs_f64(),
            };
            let toks = if completion_tokens > 0 {
                completion_tokens as f64
            } else {
                self.stream_token_chunks as f64
            };
            if toks > 0.0 && decode_secs > 0.005 {
                Some((toks / decode_secs).min(2000.0))
            } else {
                None
            }
        });

        let is_error = self.error_message.is_some()
            || self.status_code.is_some_and(|code| code >= 400);

        let input_msgs: Vec<Value> = self
            .input_messages
            .iter()
            .map(|m| {
                let mut obj = Map::new();
                obj.insert("role".to_string(), Value::String(m.role.clone()));
                obj.insert("content".to_string(), Value::String(m.content.clone()));
                if let Some(ref tcid) = m.tool_call_id {
                    obj.insert("tool_call_id".to_string(), Value::String(tcid.clone()));
                }
                if !m.tool_calls.is_empty() {
                    let tcs: Vec<Value> = m
                        .tool_calls
                        .iter()
                        .map(|tc| {
                            json!({
                                "id": tc.id,
                                "name": tc.name,
                                "arguments": tc.arguments,
                            })
                        })
                        .collect();
                    obj.insert("tool_calls".to_string(), Value::Array(tcs));
                }
                Value::Object(obj)
            })
            .collect();
        let input_messages_json =
            serde_json::to_string(&input_msgs).unwrap_or_else(|_| "[]".to_string());

        let tool_calls: Vec<Value> = self
            .output_tool_calls
            .values()
            .map(|tc| {
                json!({
                    "id": tc.id,
                    "name": tc.name,
                    "arguments": tc.arguments,
                })
            })
            .collect();
        let tool_calls_json =
            serde_json::to_string(&tool_calls).unwrap_or_else(|_| "[]".to_string());

        let mut attr_map = Map::new();
        for a in attrs {
            if !a.key.starts_with("llm.input_messages.")
                && !a.key.starts_with("llm.output_messages.")
                && a.key != "local_ai.reasoning_content"
                && a.key != "input.value"
                && a.key != "output.value"
            {
                attr_map.insert(a.key.clone(), a.value.to_json());
            }
        }
        let attributes_json =
            serde_json::to_string(&Value::Object(attr_map)).unwrap_or_else(|_| "{}".to_string());

        LlmSpanRecord {
            span_id: hex_encode(&self.span_id),
            trace_id: hex_encode(&self.trace_id),
            parent_span_id: self.parent_span_id.clone(),
            span_name: self.span_name.to_string(),
            span_kind: "LLM".to_string(),
            project_name: self.project_name.clone(),
            started_at_ms,
            ended_at_ms,
            latency_ms,
            ttft_ms,
            decode_tps,
            node: if self.node.trim().is_empty() {
                "local".to_string()
            } else {
                self.node.clone()
            },
            provider: self.provider.clone(),
            model: self.target_model.clone(),
            asked_model: self.asked_model.clone(),
            status_code: self.status_code,
            status_ok: !is_error,
            error_message: self.error_message.clone(),
            prompt_tokens,
            completion_tokens,
            reasoning_tokens,
            total_tokens,
            input_messages_json,
            output_content: self.output_content.clone(),
            reasoning_content: self.output_reasoning.clone(),
            tool_calls_json,
            attributes_json,
            source: "proxy".to_string(),
        }
    }

    pub fn finish(&mut self) {
        if self.emitted {
            return;
        }
        self.emitted = true;
        self.finalize_non_stream_body();

        if self.output_reasoning.is_empty() && self.output_content.contains("<think>") {
            let (thought, cleaned) = split_inline_think(&self.output_content);
            if let Some(t) = thought {
                self.output_reasoning = truncate_utf8(&t, MAX_STREAM_REASONING_BYTES);
                if !cleaned.is_empty() {
                    self.output_content = cleaned;
                }
            }
        }

        let end_time_unix_nano = now_unix_nanos().max(self.start_time_unix_nano);
        let is_error = self.error_message.is_some()
            || self.status_code.is_some_and(|code| code >= 400);
        let status_code_proto = if is_error { 2 } else { 1 };
        let status_msg = self.error_message.as_deref().unwrap_or("");

        let attrs = self.build_attributes();

        // 1. Always persist locally into SQLite via bounded async channel (off hot path).
        if let Some(ref tx) = self.trace_tx {
            let record = self.build_span_record(end_time_unix_nano, &attrs);
            if tx.try_send(record).is_err() {
                debug!("local trace persistence channel full; dropping span");
            }
        }

        // 2. Optionally forward to an external OTLP collector (e.g. Phoenix) only if configured.
        if let Some(ref endpoint) = self.endpoint {
            let body = encode_export_trace_request(
                &self.project_name,
                self.span_name,
                self.trace_id,
                self.span_id,
                self.parent_span_id
                    .as_deref()
                    .and_then(hex_decode_fixed::<8>),
                self.start_time_unix_nano,
                end_time_unix_nano,
                &attrs,
                status_code_proto,
                status_msg,
            );

            let endpoint = endpoint.clone();
            let project = self.project_name.clone();
            let client = self.client.clone();

            tokio::spawn(async move {
                let res = client
                    .post(&endpoint)
                    .header("content-type", "application/x-protobuf")
                    .header("x-project-name", &project)
                    .timeout(Duration::from_secs(EXPORT_TIMEOUT_SECS))
                    .body(body)
                    .send()
                    .await;
                match res {
                    Ok(resp) if !resp.status().is_success() => {
                        debug!(
                            endpoint = %endpoint,
                            status = %resp.status(),
                            "OTLP trace export rejected"
                        );
                    }
                    Err(err) => {
                        debug!(
                            endpoint = %endpoint,
                            error = %err.without_url(),
                            "OTLP trace export failed"
                        );
                    }
                    Ok(_) => {}
                }
            });
        }
    }
}

impl Drop for LlmTraceCollector {
    fn drop(&mut self) {
        if !self.emitted {
            self.finish();
        }
    }
}

// --- OTLP-to-Swarm subagent tree correlation ---

fn backend_kind_from_provider(provider: &str) -> BackendKind {
    match provider.trim().to_ascii_lowercase().as_str() {
        "ollama" => BackendKind::Ollama,
        "lmstudio" | "lm-studio" | "lm_studio" => BackendKind::LmStudio,
        "llama-server" | "llama_server" | "llamacpp" => BackendKind::LlamaServer,
        "vllm" => BackendKind::Vllm,
        "sglang" => BackendKind::Sglang,
        "mlx" => BackendKind::Mlx,
        "unsloth" => BackendKind::Unsloth,
        "strata" => BackendKind::Strata,
        _ => BackendKind::Remote,
    }
}

fn extract_span_previews(input_messages_json: &str) -> (String, Option<String>) {
    let Ok(Value::Array(msgs)) = serde_json::from_str::<Value>(input_messages_json) else {
        return (String::new(), None);
    };
    let mut prompt_preview = String::new();
    let mut system_preview = None;
    for msg in &msgs {
        let role = msg.get("role").and_then(Value::as_str).unwrap_or("");
        let content = msg.get("content").and_then(Value::as_str).unwrap_or("");
        if (role == "system" || role == "developer")
            && system_preview.is_none()
            && !content.trim().is_empty()
        {
            system_preview = Some(truncate_utf8(content, 1024));
        }
        if role == "user" && !content.trim().is_empty() {
            prompt_preview = truncate_utf8(content, 4096);
        }
    }
    if prompt_preview.is_empty()
        && let Some(last) = msgs.last()
        && let Some(content) = last.get("content").and_then(Value::as_str)
    {
        prompt_preview = truncate_utf8(content, 4096);
    }
    (prompt_preview, system_preview)
}

/// Converts an externally ingested OTLP `LlmSpanRecord` into SDK-agnostic Swarm events
/// so arbitrary multi-hop OpenTelemetry/OpenInference span trees (AGENT/CHAIN/WORKFLOW/
/// RETRIEVER/GUARDRAIL -> TOOL sparks + LLM pods) attach under `resolved_orch`.
pub fn swarm_events_from_span_with_orch(
    span: &LlmSpanRecord,
    resolved_orch: Option<&str>,
) -> Vec<SwarmEvent> {
    let orchestrator = resolved_orch
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
        .unwrap_or_else(|| {
            if span.project_name.trim().is_empty() {
                "OTLP".to_string()
            } else {
                span.project_name.clone()
            }
        });
    let node = if span.node.trim().is_empty() {
        "local".to_string()
    } else {
        span.node.clone()
    };
    let kind_lower = span.span_kind.trim().to_ascii_lowercase();
    let (prompt_preview, system_preview) = extract_span_previews(&span.input_messages_json);

    // Tool spans with a parent emit live flint sparks directly off the parent pod.
    if kind_lower == "tool"
        && let Some(ref parent_id) = span.parent_span_id
    {
        let detail = if !prompt_preview.trim().is_empty() {
            prompt_preview
        } else {
            span.output_content.clone()
        };
        let text = format!("{}({})", span.span_name, truncate_utf8(&detail, 120));
        return vec![SwarmEvent::Token {
            ts_ms: span.started_at_ms,
            request_id: parent_id.clone(),
            correlation_id: None,
            node,
            model: span.model.clone(),
            token_kind: murmur_core::SwarmTokenKind::ToolCall,
            text,
            decode_tps: 0.0,
        }];
    }

    let is_structural = matches!(
        kind_lower.as_str(),
        "agent" | "chain" | "workflow" | "retriever" | "guardrail"
    );
    let model = if is_structural && span.model.trim().is_empty() {
        span.span_name.clone()
    } else {
        span.model.clone()
    };
    let asked_model = if span.asked_model.trim().is_empty() {
        model.clone()
    } else {
        span.asked_model.clone()
    };
    let correlation_id = Some(format!("otlp-{}-{}", span.trace_id, span.span_id));
    let route_reason = if is_structural {
        Some(format!("otlp:{}", span.span_kind))
    } else {
        Some("otlp_ingest".to_string())
    };
    let task_type = if is_structural {
        Some(kind_lower)
    } else {
        (!span.span_kind.trim().is_empty()).then(|| span.span_kind.clone())
    };

    let dispatch = SwarmEvent::Dispatch {
        ts_ms: span.started_at_ms,
        request_id: span.span_id.clone(),
        correlation_id: correlation_id.clone(),
        parent_request_id: span.parent_span_id.clone(),
        orchestrator,
        agent_name: (!span.span_name.trim().is_empty()).then(|| span.span_name.clone()),
        node: node.clone(),
        backend: backend_kind_from_provider(&span.provider),
        model: model.clone(),
        asked_model,
        task_type,
        peer_access: None,
        route_reason,
        attempt: None,
        prompt_preview,
        system_preview,
        stream: false,
        trace_id: Some(span.trace_id.clone()),
        span_id: Some(span.span_id.clone()),
    };

    let complete = SwarmEvent::Complete {
        ts_ms: span.ended_at_ms.max(span.started_at_ms),
        request_id: span.span_id.clone(),
        correlation_id,
        node,
        model,
        ok: span.status_ok,
        status_code: span
            .status_code
            .unwrap_or(if span.status_ok { 200 } else { 500 }),
        latency_ms: span.latency_ms.max(0.0),
        ttft_ms: span.ttft_ms,
        decode_tps: span.decode_tps.unwrap_or(0.0).max(0.0),
        prompt_tokens: span.prompt_tokens,
        completion_tokens: span.completion_tokens,
        reasoning_tokens: span.reasoning_tokens,
        error: span.error_message.clone(),
        trace_id: Some(span.trace_id.clone()),
    };

    vec![dispatch, complete]
}

/// Converts an externally ingested OTLP `LlmSpanRecord` into lightweight
/// `SwarmEvent::Dispatch` + `SwarmEvent::Complete` events so parent->child agent
/// trees appear in the live Swarm visualizer.
pub fn swarm_events_from_span(span: &LlmSpanRecord) -> (SwarmEvent, SwarmEvent) {
    let orchestrator = if span.project_name.trim().is_empty() {
        "OTLP".to_string()
    } else {
        span.project_name.clone()
    };
    let node = if span.node.trim().is_empty() {
        "local".to_string()
    } else {
        span.node.clone()
    };
    let asked_model = if span.asked_model.trim().is_empty() {
        span.model.clone()
    } else {
        span.asked_model.clone()
    };
    let correlation_id = Some(format!("otlp-{}-{}", span.trace_id, span.span_id));
    let (prompt_preview, system_preview) = extract_span_previews(&span.input_messages_json);

    let dispatch = SwarmEvent::Dispatch {
        ts_ms: span.started_at_ms,
        request_id: span.span_id.clone(),
        correlation_id: correlation_id.clone(),
        parent_request_id: span.parent_span_id.clone(),
        orchestrator,
        agent_name: (!span.span_name.trim().is_empty()).then(|| span.span_name.clone()),
        node: node.clone(),
        backend: backend_kind_from_provider(&span.provider),
        model: span.model.clone(),
        asked_model,
        task_type: (!span.span_kind.trim().is_empty()).then(|| span.span_kind.clone()),
        peer_access: None,
        route_reason: Some("otlp_ingest".to_string()),
        attempt: None,
        prompt_preview,
        system_preview,
        stream: false,
        trace_id: Some(span.trace_id.clone()),
        span_id: Some(span.span_id.clone()),
    };

    let complete = SwarmEvent::Complete {
        ts_ms: span.ended_at_ms.max(span.started_at_ms),
        request_id: span.span_id.clone(),
        correlation_id,
        node,
        model: span.model.clone(),
        ok: span.status_ok,
        status_code: span
            .status_code
            .unwrap_or(if span.status_ok { 200 } else { 500 }),
        latency_ms: span.latency_ms.max(0.0),
        ttft_ms: span.ttft_ms,
        decode_tps: span.decode_tps.unwrap_or(0.0).max(0.0),
        prompt_tokens: span.prompt_tokens,
        completion_tokens: span.completion_tokens,
        reasoning_tokens: span.reasoning_tokens,
        error: span.error_message.clone(),
        trace_id: Some(span.trace_id.clone()),
    };

    (dispatch, complete)
}

// --- Native OTLP/HTTP trace ingest (JSON + zero-dependency Protobuf decoder) ---

pub fn parse_otlp_traces_http(
    content_type: Option<&str>,
    body: &[u8],
) -> Result<Vec<LlmSpanRecord>, String> {
    if body.is_empty() {
        return Ok(Vec::new());
    }
    let ct = content_type.unwrap_or("").to_ascii_lowercase();
    let looks_json = ct.contains("json")
        || (!ct.contains("protobuf")
            && body
                .iter()
                .find(|b| !b.is_ascii_whitespace())
                .is_some_and(|&b| b == b'{' || b == b'['));
    if looks_json {
        parse_otlp_traces_json(body)
    } else {
        parse_otlp_traces_protobuf(body)
    }
}

fn any_value_from_json(v: &Value) -> Option<Value> {
    let obj = v.as_object()?;
    if let Some(s) = obj.get("stringValue").or_else(|| obj.get("string_value")) {
        return Some(s.clone());
    }
    if let Some(i) = obj.get("intValue").or_else(|| obj.get("int_value")) {
        if let Some(n) = i.as_i64() {
            return Some(Value::from(n));
        }
        if let Some(s) = i.as_str()
            && let Ok(n) = s.parse::<i64>()
        {
            return Some(Value::from(n));
        }
        return Some(i.clone());
    }
    if let Some(d) = obj.get("doubleValue").or_else(|| obj.get("double_value")) {
        return Some(d.clone());
    }
    if let Some(b) = obj.get("boolValue").or_else(|| obj.get("bool_value")) {
        return Some(b.clone());
    }
    if let Some(arr) = obj
        .get("arrayValue")
        .or_else(|| obj.get("array_value"))
        .and_then(|a| a.get("values"))
        .and_then(Value::as_array)
    {
        let vals: Vec<Value> = arr.iter().filter_map(any_value_from_json).collect();
        return Some(Value::Array(vals));
    }
    if let Some(kv) = obj
        .get("kvlistValue")
        .or_else(|| obj.get("kvlist_value"))
        .and_then(|k| k.get("values"))
        .and_then(Value::as_array)
    {
        let mut map = Map::new();
        for item in kv {
            if let Some(k) = item.get("key").and_then(Value::as_str)
                && let Some(val) = item.get("value").and_then(any_value_from_json)
            {
                map.insert(k.to_string(), val);
            }
        }
        return Some(Value::Object(map));
    }
    None
}

fn parse_otlp_kv_array(arr: &[Value]) -> BTreeMap<String, Value> {
    let mut out = BTreeMap::new();
    for item in arr {
        let Some(key) = item.get("key").and_then(Value::as_str) else {
            continue;
        };
        if let Some(val) = item.get("value").and_then(any_value_from_json) {
            out.insert(key.to_string(), val);
        }
    }
    out
}

fn json_u64(v: Option<&Value>) -> u64 {
    let Some(val) = v else {
        return 0;
    };
    if let Some(n) = val.as_u64() {
        return n;
    }
    if let Some(n) = val.as_i64() {
        return n.max(0) as u64;
    }
    if let Some(s) = val.as_str() {
        return s.trim().parse::<u64>().unwrap_or(0);
    }
    0
}

fn attr_str(attrs: &BTreeMap<String, Value>, keys: &[&str]) -> Option<String> {
    for &k in keys {
        if let Some(v) = attrs.get(k) {
            match v {
                Value::String(s) if !s.trim().is_empty() => return Some(s.clone()),
                Value::Number(n) => return Some(n.to_string()),
                Value::Bool(b) => return Some(b.to_string()),
                Value::Object(_) | Value::Array(_) => return Some(v.to_string()),
                _ => {}
            }
        }
    }
    None
}

fn attr_u64(attrs: &BTreeMap<String, Value>, keys: &[&str]) -> Option<u64> {
    for &k in keys {
        if let Some(v) = attrs.get(k) {
            if let Some(n) = v.as_u64() {
                return Some(n);
            }
            if let Some(n) = v.as_i64()
                && n >= 0
            {
                return Some(n as u64);
            }
            if let Some(f) = v.as_f64()
                && f.is_finite()
                && f >= 0.0
            {
                return Some(f.round() as u64);
            }
            if let Some(s) = v.as_str()
                && let Ok(n) = s.trim().parse::<u64>()
            {
                return Some(n);
            }
        }
    }
    None
}

fn attr_f64(attrs: &BTreeMap<String, Value>, keys: &[&str]) -> Option<f64> {
    for &k in keys {
        if let Some(v) = attrs.get(k) {
            if let Some(f) = v.as_f64()
                && f.is_finite()
            {
                return Some(f);
            }
            if let Some(s) = v.as_str()
                && let Ok(f) = s.trim().parse::<f64>()
                && f.is_finite()
            {
                return Some(f);
            }
        }
    }
    None
}

struct RawOtlpSpan {
    trace_id: String,
    span_id: String,
    parent_span_id: Option<String>,
    name: String,
    start_ns: u64,
    end_ns: u64,
    status_code: u64,
    status_message: String,
    attrs: BTreeMap<String, Value>,
}

fn build_span_from_otlp(
    resource_attrs: &BTreeMap<String, Value>,
    raw: RawOtlpSpan,
) -> LlmSpanRecord {
    let project_name = attr_str(
        resource_attrs,
        &["openinference.project.name", "phoenix.project.name", "service.name"],
    )
    .or_else(|| attr_str(&raw.attrs, &["openinference.project.name", "project.name"]))
    .unwrap_or_else(|| "otlp".to_string());

    let span_kind = attr_str(&raw.attrs, &["openinference.span.kind", "span.kind"])
        .unwrap_or_else(|| "LLM".to_string());

    let model = attr_str(
        &raw.attrs,
        &[
            "llm.model_name",
            "gen_ai.response.model",
            "gen_ai.request.model",
            "model",
        ],
    )
    .unwrap_or_else(|| raw.name.clone());
    let asked_model =
        attr_str(&raw.attrs, &["local_ai.asked_model", "gen_ai.request.model"])
            .unwrap_or_else(|| model.clone());
    let provider = attr_str(
        &raw.attrs,
        &["llm.provider", "gen_ai.system", "local_ai.backend"],
    )
    .unwrap_or_else(|| "otlp".to_string());

    let node = attr_str(&raw.attrs, &["local_ai.node", "node"])
        .or_else(|| attr_str(resource_attrs, &["local_ai.node", "host.name"]))
        .or_else(|| {
            raw.attrs
                .get("metadata")
                .and_then(|m| match m {
                    Value::Object(map) => map.get("node").and_then(Value::as_str).map(str::to_string),
                    Value::String(s) => serde_json::from_str::<Value>(s)
                        .ok()
                        .and_then(|v| v.get("node").and_then(Value::as_str).map(str::to_string)),
                    _ => None,
                })
        })
        .or_else(|| provider.strip_prefix("remote:").map(str::to_string))
        .unwrap_or_else(|| "local".to_string());

    let started_at_ms = if raw.start_ns > 0 {
        (raw.start_ns / 1_000_000) as i64
    } else {
        (now_unix_nanos() / 1_000_000) as i64
    };
    let ended_at_ms = if raw.end_ns >= raw.start_ns && raw.end_ns > 0 {
        (raw.end_ns / 1_000_000) as i64
    } else {
        started_at_ms
    };
    let latency_ms = if raw.end_ns >= raw.start_ns && raw.end_ns > 0 {
        (raw.end_ns - raw.start_ns) as f64 / 1_000_000.0
    } else {
        0.0
    };

    let prompt_tokens = attr_u64(
        &raw.attrs,
        &[
            "llm.token_count.prompt",
            "gen_ai.usage.input_tokens",
            "gen_ai.usage.prompt_tokens",
        ],
    )
    .unwrap_or(0);
    let completion_tokens = attr_u64(
        &raw.attrs,
        &[
            "llm.token_count.completion",
            "gen_ai.usage.output_tokens",
            "gen_ai.usage.completion_tokens",
        ],
    )
    .unwrap_or(0);
    let mut reasoning_tokens = attr_u64(
        &raw.attrs,
        &[
            "llm.token_count.completion_details.reasoning",
            "llm.token_count.reasoning",
        ],
    )
    .unwrap_or(0);
    let total_tokens = attr_u64(&raw.attrs, &["llm.token_count.total", "gen_ai.usage.total_tokens"])
        .unwrap_or_else(|| prompt_tokens.saturating_add(completion_tokens));

    let ttft_ms = attr_f64(&raw.attrs, &["llm.ttft_ms", "local_ai.ttft_ms"]);
    let decode_tps = attr_f64(&raw.attrs, &["llm.decode_tps", "local_ai.decode_tps"]).or_else(|| {
        if completion_tokens > 0 && latency_ms > 5.0 {
            Some(((completion_tokens as f64) / (latency_ms / 1000.0)).min(2000.0))
        } else {
            None
        }
    });

    // Reconstruct input messages from OpenInference indexed keys, or fallback to `input.value`.
    let mut indexed_in: BTreeMap<usize, Map<String, Value>> = BTreeMap::new();
    let mut indexed_tcs: BTreeMap<usize, Map<String, Value>> = BTreeMap::new();
    for (k, v) in &raw.attrs {
        if let Some(rest) = k.strip_prefix("llm.input_messages.")
            && let Some((idx_s, field)) = rest.split_once(".message.")
            && let Ok(idx) = idx_s.parse::<usize>()
        {
            let entry = indexed_in.entry(idx).or_default();
            if field == "role" || field == "content" || field == "tool_call_id" {
                entry.insert(field.to_string(), v.clone());
            }
        }
        if let Some(rest) = k.strip_prefix("llm.output_messages.0.message.tool_calls.")
            && let Some((idx_s, field)) = rest.split_once(".tool_call.")
            && let Ok(idx) = idx_s.parse::<usize>()
        {
            let entry = indexed_tcs.entry(idx).or_default();
            match field {
                "id" => {
                    entry.insert("id".to_string(), v.clone());
                }
                "function.name" => {
                    entry.insert("name".to_string(), v.clone());
                }
                "function.arguments" => {
                    entry.insert("arguments".to_string(), v.clone());
                }
                _ => {}
            }
        }
    }
    let input_messages: Vec<Value> = if !indexed_in.is_empty() {
        indexed_in
            .into_values()
            .map(|mut m| {
                m.entry("role".to_string())
                    .or_insert_with(|| Value::String("user".to_string()));
                m.entry("content".to_string())
                    .or_insert_with(|| Value::String(String::new()));
                Value::Object(m)
            })
            .collect()
    } else if let Some(input_val) = attr_str(&raw.attrs, &["input.value"]) {
        vec![json!({"role": "user", "content": truncate_utf8(&input_val, MAX_MESSAGE_CONTENT_BYTES)})]
    } else {
        Vec::new()
    };
    let input_messages_json =
        serde_json::to_string(&input_messages).unwrap_or_else(|_| "[]".to_string());

    let mut output_content = attr_str(
        &raw.attrs,
        &["llm.output_messages.0.message.content", "output.value"],
    )
    .unwrap_or_default();
    let mut reasoning_content = attr_str(
        &raw.attrs,
        &[
            "local_ai.reasoning_content",
            "llm.output_messages.0.message.reasoning_content",
            "llm.reasoning",
        ],
    )
    .unwrap_or_default();
    if reasoning_content.is_empty() && output_content.contains("<think>") {
        let (thought, cleaned) = split_inline_think(&output_content);
        if let Some(t) = thought {
            reasoning_content = truncate_utf8(&t, MAX_STREAM_REASONING_BYTES);
            if !cleaned.is_empty() {
                output_content = cleaned;
            }
        }
    }
    if reasoning_tokens == 0 && !reasoning_content.is_empty() {
        let est = (reasoning_content.chars().count() as u64).div_ceil(4);
        reasoning_tokens = if completion_tokens > 0 {
            est.min(completion_tokens)
        } else {
            est
        };
    }

    let tool_calls: Vec<Value> = indexed_tcs.into_values().map(Value::Object).collect();
    let tool_calls_json =
        serde_json::to_string(&tool_calls).unwrap_or_else(|_| "[]".to_string());

    let http_status = attr_u64(&raw.attrs, &["http.status_code", "http.response.status_code"])
        .and_then(|c| u16::try_from(c).ok());
    let is_error = raw.status_code == 2
        || http_status.is_some_and(|c| c >= 400)
        || raw.attrs.contains_key("exception.message");
    let error_message = if !raw.status_message.trim().is_empty() {
        Some(truncate_utf8(raw.status_message.trim(), MAX_IO_VALUE_BYTES))
    } else if is_error {
        attr_str(&raw.attrs, &["exception.message", "error.message", "error.type"])
    } else {
        None
    };

    let mut attr_obj = Map::new();
    for (k, v) in resource_attrs {
        attr_obj.insert(format!("resource.{k}"), v.clone());
    }
    for (k, v) in raw.attrs {
        if !k.starts_with("llm.input_messages.") && !k.starts_with("llm.output_messages.") {
            attr_obj.insert(k, v);
        }
    }
    let attributes_json =
        serde_json::to_string(&Value::Object(attr_obj)).unwrap_or_else(|_| "{}".to_string());

    let span_id = if raw.span_id.trim().is_empty() {
        hex_encode(&generate_span_id())
    } else {
        raw.span_id
    };
    let trace_id = if raw.trace_id.trim().is_empty() {
        hex_encode(&generate_trace_id())
    } else {
        raw.trace_id
    };

    LlmSpanRecord {
        span_id,
        trace_id,
        parent_span_id: raw.parent_span_id.filter(|s| !s.trim().is_empty()),
        span_name: if raw.name.trim().is_empty() {
            "Span".to_string()
        } else {
            raw.name
        },
        span_kind,
        project_name,
        started_at_ms,
        ended_at_ms,
        latency_ms,
        ttft_ms,
        decode_tps,
        node,
        provider,
        model,
        asked_model,
        status_code: http_status,
        status_ok: !is_error,
        error_message,
        prompt_tokens,
        completion_tokens,
        reasoning_tokens,
        total_tokens,
        input_messages_json,
        output_content: truncate_utf8(&output_content, MAX_STREAM_CONTENT_BYTES),
        reasoning_content: truncate_utf8(&reasoning_content, MAX_STREAM_REASONING_BYTES),
        tool_calls_json,
        attributes_json,
        source: "otlp_ingest".to_string(),
    }
}

pub fn parse_otlp_traces_json(body: &[u8]) -> Result<Vec<LlmSpanRecord>, String> {
    let root: Value =
        serde_json::from_slice(body).map_err(|e| format!("invalid OTLP JSON payload: {e}"))?;
    let mut out = Vec::new();
    let Some(res_spans) = root
        .get("resourceSpans")
        .or_else(|| root.get("resource_spans"))
        .and_then(Value::as_array)
    else {
        return Ok(out);
    };

    for rs in res_spans {
        let resource_attrs = rs
            .get("resource")
            .and_then(|r| r.get("attributes"))
            .and_then(Value::as_array)
            .map(|arr| parse_otlp_kv_array(arr))
            .unwrap_or_default();

        let Some(scope_spans) = rs
            .get("scopeSpans")
            .or_else(|| rs.get("scope_spans"))
            .and_then(Value::as_array)
        else {
            continue;
        };

        for ss in scope_spans {
            let Some(spans) = ss.get("spans").and_then(Value::as_array) else {
                continue;
            };
            for sp in spans {
                let trace_id = sp
                    .get("traceId")
                    .or_else(|| sp.get("trace_id"))
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                let span_id = sp
                    .get("spanId")
                    .or_else(|| sp.get("span_id"))
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                let parent_span_id = sp
                    .get("parentSpanId")
                    .or_else(|| sp.get("parent_span_id"))
                    .and_then(Value::as_str)
                    .filter(|s| !s.trim().is_empty())
                    .map(str::to_string);
                let name = sp
                    .get("name")
                    .and_then(Value::as_str)
                    .unwrap_or("Span")
                    .to_string();
                let start_ns = json_u64(
                    sp.get("startTimeUnixNano")
                        .or_else(|| sp.get("start_time_unix_nano")),
                );
                let end_ns = json_u64(
                    sp.get("endTimeUnixNano")
                        .or_else(|| sp.get("end_time_unix_nano")),
                );
                let status_obj = sp.get("status");
                let status_code = status_obj
                    .and_then(|s| s.get("code"))
                    .map(|c| {
                        if let Some(n) = c.as_u64() {
                            n
                        } else if let Some(s) = c.as_str() {
                            if s.contains("ERROR") {
                                2
                            } else if s.contains("OK") {
                                1
                            } else {
                                0
                            }
                        } else {
                            0
                        }
                    })
                    .unwrap_or(0);
                let status_message = status_obj
                    .and_then(|s| s.get("message"))
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                let attrs = sp
                    .get("attributes")
                    .and_then(Value::as_array)
                    .map(|arr| parse_otlp_kv_array(arr))
                    .unwrap_or_default();

                out.push(build_span_from_otlp(
                    &resource_attrs,
                    RawOtlpSpan {
                        trace_id,
                        span_id,
                        parent_span_id,
                        name,
                        start_ns,
                        end_ns,
                        status_code,
                        status_message,
                        attrs,
                    },
                ));
            }
        }
    }

    Ok(out)
}

fn pb_decode_varint(buf: &[u8], pos: &mut usize) -> Result<u64, String> {
    let mut result = 0u64;
    let mut shift = 0u32;
    loop {
        if *pos >= buf.len() || shift >= 64 {
            return Err("truncated protobuf varint".to_string());
        }
        let b = buf[*pos];
        *pos += 1;
        result |= u64::from(b & 0x7f) << shift;
        if b & 0x80 == 0 {
            return Ok(result);
        }
        shift += 7;
    }
}

enum PbValue<'a> {
    Varint(u64),
    Fixed64(u64),
    Bytes(&'a [u8]),
    Fixed32,
}

fn pb_read_fields(buf: &[u8]) -> Result<Vec<(u32, PbValue<'_>)>, String> {
    let mut pos = 0usize;
    let mut out = Vec::new();
    while pos < buf.len() {
        let tag = pb_decode_varint(buf, &mut pos)?;
        let field_num = (tag >> 3) as u32;
        let wire = (tag & 0x7) as u8;
        let val = match wire {
            0 => PbValue::Varint(pb_decode_varint(buf, &mut pos)?),
            1 => {
                if pos + 8 > buf.len() {
                    return Err("truncated protobuf fixed64".to_string());
                }
                let v = u64::from_le_bytes(buf[pos..pos + 8].try_into().unwrap_or([0; 8]));
                pos += 8;
                PbValue::Fixed64(v)
            }
            2 => {
                let len = pb_decode_varint(buf, &mut pos)? as usize;
                if pos.saturating_add(len) > buf.len() {
                    return Err("truncated protobuf length-delimited field".to_string());
                }
                let slice = &buf[pos..pos + len];
                pos += len;
                PbValue::Bytes(slice)
            }
            5 => {
                if pos + 4 > buf.len() {
                    return Err("truncated protobuf fixed32".to_string());
                }
                pos += 4;
                PbValue::Fixed32
            }
            other => return Err(format!("unsupported protobuf wire type {other}")),
        };
        out.push((field_num, val));
    }
    Ok(out)
}

fn pb_parse_any_value(buf: &[u8]) -> Result<Option<Value>, String> {
    for (field, val) in pb_read_fields(buf)? {
        match (field, val) {
            (1, PbValue::Bytes(b)) => {
                return Ok(Some(Value::String(String::from_utf8_lossy(b).into_owned())));
            }
            (2, PbValue::Varint(v)) => return Ok(Some(Value::Bool(v != 0))),
            (3, PbValue::Varint(v)) => return Ok(Some(Value::from(v as i64))),
            (4, PbValue::Fixed64(bits)) => return Ok(Some(Value::from(f64::from_bits(bits)))),
            (5, PbValue::Bytes(b)) => {
                let mut arr = Vec::new();
                for (af, av) in pb_read_fields(b)? {
                    if af == 1
                        && let PbValue::Bytes(item_b) = av
                        && let Some(item_v) = pb_parse_any_value(item_b)?
                    {
                        arr.push(item_v);
                    }
                }
                return Ok(Some(Value::Array(arr)));
            }
            (6, PbValue::Bytes(b)) => {
                let mut map = Map::new();
                for (kf, kv) in pb_read_fields(b)? {
                    if kf == 1
                        && let PbValue::Bytes(kv_b) = kv
                        && let Some((k, v)) = pb_parse_kv(kv_b)?
                    {
                        map.insert(k, v);
                    }
                }
                return Ok(Some(Value::Object(map)));
            }
            (7, PbValue::Bytes(b)) => return Ok(Some(Value::String(hex_encode(b)))),
            (_, PbValue::Fixed32) => {}
            _ => {}
        }
    }
    Ok(None)
}

fn pb_parse_kv(buf: &[u8]) -> Result<Option<(String, Value)>, String> {
    let mut key = String::new();
    let mut val = None;
    for (field, v) in pb_read_fields(buf)? {
        match (field, v) {
            (1, PbValue::Bytes(b)) => key = String::from_utf8_lossy(b).into_owned(),
            (2, PbValue::Bytes(b)) => val = pb_parse_any_value(b)?,
            _ => {}
        }
    }
    if key.is_empty() {
        Ok(None)
    } else {
        Ok(val.map(|v| (key, v)))
    }
}

pub fn parse_otlp_traces_protobuf(body: &[u8]) -> Result<Vec<LlmSpanRecord>, String> {
    let mut out = Vec::new();
    for (root_f, root_v) in pb_read_fields(body)? {
        if root_f != 1 {
            continue;
        }
        let PbValue::Bytes(rs_bytes) = root_v else {
            continue;
        };
        let mut resource_attrs = BTreeMap::new();
        let mut scope_spans_list: Vec<&[u8]> = Vec::new();
        for (rs_f, rs_v) in pb_read_fields(rs_bytes)? {
            match (rs_f, rs_v) {
                (1, PbValue::Bytes(res_b)) => {
                    for (rf, rv) in pb_read_fields(res_b)? {
                        if rf == 1
                            && let PbValue::Bytes(kv_b) = rv
                            && let Some((k, v)) = pb_parse_kv(kv_b)?
                        {
                            resource_attrs.insert(k, v);
                        }
                    }
                }
                (2, PbValue::Bytes(ss_b)) => scope_spans_list.push(ss_b),
                _ => {}
            }
        }

        for ss_b in scope_spans_list {
            for (ss_f, ss_v) in pb_read_fields(ss_b)? {
                if ss_f != 2 {
                    continue;
                }
                let PbValue::Bytes(sp_b) = ss_v else {
                    continue;
                };
                let mut trace_id = String::new();
                let mut span_id = String::new();
                let mut parent_span_id = None;
                let mut name = String::new();
                let mut start_ns = 0u64;
                let mut end_ns = 0u64;
                let mut status_code = 0u64;
                let mut status_message = String::new();
                let mut attrs = BTreeMap::new();

                for (sf, sv) in pb_read_fields(sp_b)? {
                    match (sf, sv) {
                        (1, PbValue::Bytes(b)) => trace_id = hex_encode(b),
                        (2, PbValue::Bytes(b)) => span_id = hex_encode(b),
                        (4, PbValue::Bytes(b)) if !b.is_empty() => {
                            parent_span_id = Some(hex_encode(b));
                        }
                        (5, PbValue::Bytes(b)) => name = String::from_utf8_lossy(b).into_owned(),
                        (7, PbValue::Fixed64(v)) => start_ns = v,
                        (8, PbValue::Fixed64(v)) => end_ns = v,
                        (9, PbValue::Bytes(kv_b)) => {
                            if let Some((k, v)) = pb_parse_kv(kv_b)? {
                                attrs.insert(k, v);
                            }
                        }
                        (15, PbValue::Bytes(st_b)) => {
                            for (st_f, st_v) in pb_read_fields(st_b)? {
                                match (st_f, st_v) {
                                    (2, PbValue::Bytes(m)) => {
                                        status_message = String::from_utf8_lossy(m).into_owned();
                                    }
                                    (3, PbValue::Varint(c)) => status_code = c,
                                    _ => {}
                                }
                            }
                        }
                        _ => {}
                    }
                }

                out.push(build_span_from_otlp(
                    &resource_attrs,
                    RawOtlpSpan {
                        trace_id,
                        span_id,
                        parent_span_id,
                        name,
                        start_ns,
                        end_ns,
                        status_code,
                        status_message,
                        attrs,
                    },
                ));
            }
        }
    }
    Ok(out)
}

// --- Zero-dependency standard Protobuf wire encoder for OTLP traces ---

fn encode_varint(out: &mut Vec<u8>, mut value: u64) {
    loop {
        let mut byte = (value & 0x7f) as u8;
        value >>= 7;
        if value != 0 {
            byte |= 0x80;
        }
        out.push(byte);
        if value == 0 {
            break;
        }
    }
}

fn encode_tag(out: &mut Vec<u8>, field_number: u32, wire_type: u8) {
    encode_varint(out, ((field_number as u64) << 3) | u64::from(wire_type));
}

fn encode_len_delimited(out: &mut Vec<u8>, field_number: u32, bytes: &[u8]) {
    encode_tag(out, field_number, 2);
    encode_varint(out, bytes.len() as u64);
    out.extend_from_slice(bytes);
}

fn encode_string(out: &mut Vec<u8>, field_number: u32, s: &str) {
    encode_len_delimited(out, field_number, s.as_bytes());
}

fn encode_varint_field(out: &mut Vec<u8>, field_number: u32, value: u64) {
    encode_tag(out, field_number, 0);
    encode_varint(out, value);
}

fn encode_fixed64_field(out: &mut Vec<u8>, field_number: u32, value: u64) {
    encode_tag(out, field_number, 1);
    out.extend_from_slice(&value.to_le_bytes());
}

fn encode_key_value(out: &mut Vec<u8>, attr: &SpanAttr) {
    let mut kv = Vec::new();
    encode_string(&mut kv, 1, &attr.key);

    let mut any_val = Vec::new();
    match &attr.value {
        SpanAttrValue::String(s) => encode_string(&mut any_val, 1, s),
        SpanAttrValue::Bool(b) => encode_varint_field(&mut any_val, 2, u64::from(*b)),
        SpanAttrValue::Int(i) => encode_varint_field(&mut any_val, 3, *i as u64),
        SpanAttrValue::Double(d) => encode_fixed64_field(&mut any_val, 4, d.to_bits()),
    }
    encode_len_delimited(&mut kv, 2, &any_val);

    encode_len_delimited(out, 1, &kv);
}

fn encode_span_attribute(out: &mut Vec<u8>, field_number: u32, attr: &SpanAttr) {
    let mut kv = Vec::new();
    encode_string(&mut kv, 1, &attr.key);

    let mut any_val = Vec::new();
    match &attr.value {
        SpanAttrValue::String(s) => encode_string(&mut any_val, 1, s),
        SpanAttrValue::Bool(b) => encode_varint_field(&mut any_val, 2, u64::from(*b)),
        SpanAttrValue::Int(i) => encode_varint_field(&mut any_val, 3, *i as u64),
        SpanAttrValue::Double(d) => encode_fixed64_field(&mut any_val, 4, d.to_bits()),
    }
    encode_len_delimited(&mut kv, 2, &any_val);

    encode_len_delimited(out, field_number, &kv);
}

#[allow(clippy::too_many_arguments)]
fn encode_export_trace_request(
    project_name: &str,
    span_name: &str,
    trace_id: [u8; 16],
    span_id: [u8; 8],
    parent_span_id: Option<[u8; 8]>,
    start_time_unix_nano: u64,
    end_time_unix_nano: u64,
    attrs: &[SpanAttr],
    status_code: u64,
    status_message: &str,
) -> Vec<u8> {
    let mut resource = Vec::new();
    encode_key_value(
        &mut resource,
        &SpanAttr::string("service.name", "murmurd"),
    );
    encode_key_value(
        &mut resource,
        &SpanAttr::string("openinference.project.name", project_name),
    );

    let mut scope = Vec::new();
    encode_string(&mut scope, 1, "murmurd");
    encode_string(&mut scope, 2, env!("CARGO_PKG_VERSION"));

    let mut status = Vec::new();
    if !status_message.is_empty() {
        encode_string(&mut status, 2, status_message);
    }
    encode_varint_field(&mut status, 3, status_code);

    let mut span = Vec::new();
    encode_len_delimited(&mut span, 1, &trace_id);
    encode_len_delimited(&mut span, 2, &span_id);
    if let Some(pid) = parent_span_id {
        encode_len_delimited(&mut span, 4, &pid);
    }
    encode_string(&mut span, 5, span_name);
    encode_varint_field(&mut span, 6, 1); // SPAN_KIND_INTERNAL
    encode_fixed64_field(&mut span, 7, start_time_unix_nano);
    encode_fixed64_field(&mut span, 8, end_time_unix_nano);
    for attr in attrs {
        encode_span_attribute(&mut span, 9, attr);
    }
    encode_len_delimited(&mut span, 15, &status);

    let mut scope_spans = Vec::new();
    encode_len_delimited(&mut scope_spans, 1, &scope);
    encode_len_delimited(&mut scope_spans, 2, &span);

    let mut resource_spans = Vec::new();
    encode_len_delimited(&mut resource_spans, 1, &resource);
    encode_len_delimited(&mut resource_spans, 2, &scope_spans);

    let mut request = Vec::new();
    encode_len_delimited(&mut request, 1, &resource_spans);
    request
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn protobuf_wire_encode_and_decode_round_trip() {
        let trace_id = [1u8; 16];
        let span_id = [2u8; 8];
        let parent_id = [3u8; 8];
        let attrs = vec![
            SpanAttr::string("openinference.span.kind", "LLM"),
            SpanAttr::string("llm.model_name", "demo-model"),
            SpanAttr::string("local_ai.node", "colab"),
            SpanAttr::int("llm.token_count.prompt", 12),
            SpanAttr::int("llm.token_count.completion", 34),
            SpanAttr::string("input.value", "hello"),
            SpanAttr::string("output.value", "world"),
            SpanAttr::bool("custom.flag", true),
            SpanAttr::double("custom.score", 0.75),
        ];

        let encoded = encode_export_trace_request(
            "murmur",
            "ChatCompletion",
            trace_id,
            span_id,
            Some(parent_id),
            1_700_000_000_000_000_000,
            1_700_000_001_500_000_000,
            &attrs,
            1,
            "",
        );

        let decoded = parse_otlp_traces_protobuf(&encoded).expect("decode protobuf");
        assert_eq!(decoded.len(), 1);
        let sp = &decoded[0];
        assert_eq!(sp.trace_id, hex_encode(&trace_id));
        assert_eq!(sp.span_id, hex_encode(&span_id));
        assert_eq!(sp.parent_span_id.as_deref(), Some(hex_encode(&parent_id).as_str()));
        assert_eq!(sp.project_name, "murmur");
        assert_eq!(sp.model, "demo-model");
        assert_eq!(sp.node, "colab");
        assert_eq!(sp.prompt_tokens, 12);
        assert_eq!(sp.completion_tokens, 34);
        assert_eq!(sp.total_tokens, 46);
        assert!((sp.latency_ms - 1500.0).abs() < 1.0);
        assert_eq!(sp.output_content, "world");
        assert!(sp.status_ok);
        assert_eq!(sp.source, "otlp_ingest");
    }

    #[test]
    fn json_otlp_ingest_extracts_openinference_attributes() {
        let payload = serde_json::json!({
            "resourceSpans": [{
                "resource": {
                    "attributes": [
                        {"key": "openinference.project.name", "value": {"stringValue": "dspy-eval"}}
                    ]
                },
                "scopeSpans": [{
                    "spans": [{
                        "traceId": "0123456789abcdef0123456789abcdef",
                        "spanId": "fedcba9876543210",
                        "parentSpanId": "0011223344556677",
                        "name": "DSPy.Predict",
                        "startTimeUnixNano": "1766600000000000000",
                        "endTimeUnixNano": "1766600002200000000",
                        "status": {"code": 1},
                        "attributes": [
                            {"key": "openinference.span.kind", "value": {"stringValue": "LLM"}},
                            {"key": "llm.model_name", "value": {"stringValue": "model-x"}},
                            {"key": "llm.token_count.prompt", "value": {"intValue": "120"}},
                            {"key": "llm.token_count.completion", "value": {"intValue": "45"}},
                            {"key": "input.value", "value": {"stringValue": "Summarize patch"}},
                            {"key": "output.value", "value": {"stringValue": "<think>checking diff</think>Patch looks solid."}},
                            {"key": "metadata", "value": {"stringValue": "{\"node\":\"nyx\"}"}}
                        ]
                    }]
                }]
            }]
        });
        let spans = parse_otlp_traces_http(
            Some("application/json"),
            payload.to_string().as_bytes(),
        )
        .expect("parse otlp json");
        assert_eq!(spans.len(), 1);
        let sp = &spans[0];
        assert_eq!(sp.project_name, "dspy-eval");
        assert_eq!(sp.node, "nyx");
        assert_eq!(sp.model, "model-x");
        assert_eq!(sp.prompt_tokens, 120);
        assert_eq!(sp.completion_tokens, 45);
        assert_eq!(sp.reasoning_content, "checking diff");
        assert_eq!(sp.output_content, "Patch looks solid.");
        assert!((sp.latency_ms - 2200.0).abs() < 1.0);
    }

    #[test]
    fn collector_assembles_sse_deltas_tool_calls_usage_and_local_record() {
        let payload = serde_json::json!({
            "model": "gemma-4-12B-agentic-v2",
            "temperature": 0.2,
            "stream": true,
            "messages": [
                {"role": "system", "content": "Be brief."},
                {"role": "user", "content": "Check status"}
            ]
        });
        let (tx, mut rx) = mpsc::channel(4);
        let mut collector = LlmTraceCollector::new(
            None,
            "murmur".to_string(),
            reqwest::Client::new(),
            Some(tx),
            "/v1/chat/completions",
            "gemma-4-12B-agentic-v2",
            "gemma-4-12B-agentic-v2",
            "local",
            "llama-server",
            None,
            payload.as_object().unwrap(),
        );
        collector.set_status(200);
        collector.record_sse_json(&serde_json::json!({
            "choices": [{
                "delta": {
                    "role": "assistant",
                    "reasoning_content": "Let me ",
                    "content": "Done: "
                }
            }]
        }));
        collector.record_sse_json(&serde_json::json!({
            "choices": [{
                "delta": {
                    "content": "ok",
                    "tool_calls": [{
                        "index": 0,
                        "id": "call_1",
                        "function": {"name": "run_cmd", "arguments": "{\"cmd\":"}
                    }]
                }
            }]
        }));
        collector.record_sse_json(&serde_json::json!({
            "choices": [{
                "delta": {
                    "tool_calls": [{
                        "index": 0,
                        "function": {"arguments": "\"ls\"}"}
                    }]
                }
            }],
            "usage": {"prompt_tokens": 10, "completion_tokens": 5, "total_tokens": 15}
        }));
        collector.finish();

        let rec = rx.try_recv().expect("local span persisted even without Phoenix endpoint");
        assert_eq!(rec.output_content, "Done: ok");
        assert_eq!(rec.reasoning_content, "Let me ");
        assert!(rec.tool_calls_json.contains("call_1"));
        assert_eq!(rec.total_tokens, 15);
        assert_eq!(rec.node, "local");
        assert_eq!(rec.source, "proxy");
        assert!(rec.ttft_ms.is_some());
    }

    #[test]
    fn collector_extracts_non_stream_response_and_truncates_utf8() {
        let payload = serde_json::json!({
            "model": "test-model",
            "messages": [{"role": "user", "content": "hi"}]
        });
        let mut collector = LlmTraceCollector::new(
            None,
            "murmur".to_string(),
            reqwest::Client::new(),
            None,
            "/v1/chat/completions",
            "test-model",
            "test-model",
            "local",
            "ollama",
            None,
            payload.as_object().unwrap(),
        );
        collector.set_status(200);
        let body = serde_json::json!({
            "choices": [{
                "message": {
                    "role": "assistant",
                    "content": "WORKERS_LIVE_OK",
                    "reasoning": "straight answer"
                }
            }],
            "usage": {"prompt_tokens": 7, "completion_tokens": 3}
        });
        collector.record_non_stream_chunk(body.to_string().as_bytes());
        collector.finalize_non_stream_body();
        let attrs = collector.build_attributes();
        assert!(attrs.iter().any(
            |a| a.key == "output.value" && matches!(&a.value, SpanAttrValue::String(s) if s == "WORKERS_LIVE_OK")
        ));
        assert!(attrs.iter().any(
            |a| a.key == "llm.token_count.total" && matches!(&a.value, SpanAttrValue::Int(10))
        ));

        let truncated = truncate_utf8("héllo 🚀 world", 8);
        assert!(truncated.len() <= 8);
        assert!(std::str::from_utf8(truncated.as_bytes()).is_ok());
        collector.emitted = true;
    }

    #[test]
    fn swarm_events_from_span_links_parent_child_and_fields() {
        let span = LlmSpanRecord {
            span_id: "child-span-1".to_string(),
            trace_id: "trace-abc".to_string(),
            parent_span_id: Some("parent-span-0".to_string()),
            span_name: "DSPy.Verify".to_string(),
            span_kind: "LLM".to_string(),
            project_name: "dspy-eval".to_string(),
            started_at_ms: 1_750_000_001_000,
            ended_at_ms: 1_750_000_002_500,
            latency_ms: 1500.0,
            ttft_ms: Some(120.0),
            decode_tps: Some(45.0),
            node: "nyx".to_string(),
            provider: "remote:nyx".to_string(),
            model: "demo-model".to_string(),
            asked_model: "nyx/demo-model".to_string(),
            status_code: Some(500),
            status_ok: false,
            error_message: Some("timeout".to_string()),
            prompt_tokens: 300,
            completion_tokens: 75,
            reasoning_tokens: 15,
            total_tokens: 375,
            input_messages_json: serde_json::json!([
                {"role": "system", "content": "Verify code."},
                {"role": "user", "content": "Check bounds."}
            ])
            .to_string(),
            output_content: String::new(),
            reasoning_content: String::new(),
            tool_calls_json: "[]".to_string(),
            attributes_json: "{}".to_string(),
            source: "otlp_ingest".to_string(),
        };

        let (dispatch, complete) = swarm_events_from_span(&span);
        match dispatch {
            SwarmEvent::Dispatch {
                request_id,
                parent_request_id,
                orchestrator,
                agent_name,
                node,
                prompt_preview,
                system_preview,
                trace_id,
                span_id,
                ..
            } => {
                assert_eq!(request_id, "child-span-1");
                assert_eq!(parent_request_id.as_deref(), Some("parent-span-0"));
                assert_eq!(orchestrator, "dspy-eval");
                assert_eq!(agent_name.as_deref(), Some("DSPy.Verify"));
                assert_eq!(node, "nyx");
                assert_eq!(prompt_preview, "Check bounds.");
                assert_eq!(system_preview.as_deref(), Some("Verify code."));
                assert_eq!(trace_id.as_deref(), Some("trace-abc"));
                assert_eq!(span_id.as_deref(), Some("child-span-1"));
            }
            other => panic!("expected Dispatch, got {other:?}"),
        }
        match complete {
            SwarmEvent::Complete {
                request_id,
                ok,
                status_code,
                latency_ms,
                prompt_tokens,
                completion_tokens,
                reasoning_tokens,
                error,
                ..
            } => {
                assert_eq!(request_id, "child-span-1");
                assert!(!ok);
                assert_eq!(status_code, 500);
                assert!((latency_ms - 1500.0).abs() < 0.01);
                assert_eq!(prompt_tokens, 300);
                assert_eq!(completion_tokens, 75);
                assert_eq!(reasoning_tokens, 15);
                assert_eq!(error.as_deref(), Some("timeout"));
            }
            other => panic!("expected Complete, got {other:?}"),
        }
    }

    #[test]
    fn otlp_three_level_agent_tool_llm_tree_attaches_to_resolved_core() {
        let base_span = LlmSpanRecord {
            trace_id: "trace-tree".to_string(),
            span_id: "agent-0".to_string(),
            parent_span_id: None,
            project_name: "FuzzerLLM".to_string(),
            span_name: "ResearchAgent".to_string(),
            span_kind: "AGENT".to_string(),
            model: String::new(),
            asked_model: String::new(),
            node: "nyx".to_string(),
            provider: "openai".to_string(),
            started_at_ms: 1_000,
            ended_at_ms: 2_000,
            latency_ms: 1000.0,
            ttft_ms: None,
            decode_tps: None,
            prompt_tokens: 0,
            completion_tokens: 0,
            reasoning_tokens: 0,
            total_tokens: 0,
            status_ok: true,
            status_code: Some(200),
            error_message: None,
            input_messages_json: "[]".to_string(),
            output_content: String::new(),
            reasoning_content: String::new(),
            tool_calls_json: "[]".to_string(),
            attributes_json: "{}".to_string(),
            source: "otlp_ingest".to_string(),
        };

        let tool_span = LlmSpanRecord {
            span_id: "tool-1".to_string(),
            parent_span_id: Some("agent-0".to_string()),
            span_name: "search_docs".to_string(),
            span_kind: "TOOL".to_string(),
            output_content: "found 3 hits".to_string(),
            ..base_span.clone()
        };

        let llm_span = LlmSpanRecord {
            span_id: "llm-2".to_string(),
            parent_span_id: Some("agent-0".to_string()),
            span_name: "ChatCompletion".to_string(),
            span_kind: "LLM".to_string(),
            model: "qwen3-coder".to_string(),
            asked_model: "qwen3-coder".to_string(),
            ..base_span.clone()
        };

        let resolved = "Antigravity · FuzzerLLM";

        let agent_evs = swarm_events_from_span_with_orch(&base_span, Some(resolved));
        assert_eq!(agent_evs.len(), 2);
        match &agent_evs[0] {
            SwarmEvent::Dispatch {
                orchestrator,
                task_type,
                model,
                route_reason,
                ..
            } => {
                assert_eq!(orchestrator, resolved);
                assert_eq!(task_type.as_deref(), Some("agent"));
                assert_eq!(model, "ResearchAgent");
                assert_eq!(route_reason.as_deref(), Some("otlp:AGENT"));
            }
            other => panic!("expected Dispatch, got {other:?}"),
        }

        let tool_evs = swarm_events_from_span_with_orch(&tool_span, Some(resolved));
        assert_eq!(tool_evs.len(), 1);
        match &tool_evs[0] {
            SwarmEvent::Token {
                request_id,
                token_kind,
                text,
                ..
            } => {
                assert_eq!(request_id, "agent-0");
                assert_eq!(*token_kind, murmur_core::SwarmTokenKind::ToolCall);
                assert!(text.starts_with("search_docs("));
            }
            other => panic!("expected Token(ToolCall), got {other:?}"),
        }

        let llm_evs = swarm_events_from_span_with_orch(&llm_span, Some(resolved));
        assert_eq!(llm_evs.len(), 2);
        match &llm_evs[0] {
            SwarmEvent::Dispatch {
                orchestrator,
                parent_request_id,
                model,
                ..
            } => {
                assert_eq!(orchestrator, resolved);
                assert_eq!(parent_request_id.as_deref(), Some("agent-0"));
                assert_eq!(model, "qwen3-coder");
            }
            other => panic!("expected Dispatch, got {other:?}"),
        }
    }
}
