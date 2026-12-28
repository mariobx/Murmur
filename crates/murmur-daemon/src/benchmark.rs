#![forbid(unsafe_code)]

use std::time::{Duration, Instant};

use futures_util::StreamExt;
use murmur_core::{BackendKind, BenchmarkRecord, HardwareSnapshot, RemoteNode, RemoteProtocol, SecretString};
use serde_json::{Value, json};

const BYTES_PER_GIB: f64 = 1024.0 * 1024.0 * 1024.0;
const HW_SAMPLE_INTERVAL: Duration = Duration::from_millis(200);
const MIN_DECODE_WINDOW_S: f64 = 0.001;
const MAX_ERROR_SNIPPET_CHARS: usize = 200;

#[derive(Debug, Clone)]
pub struct BenchmarkConfig {
    pub model: String,
    pub display_name: String,
    pub backend: BackendKind,
    /// Optional explicit engine identifier (e.g. `remote:colab`) for `BenchmarkRecord.engine`.
    pub engine_override: Option<String>,
    pub base_url: String,
    pub api_key: Option<SecretString>,
    pub max_tokens: u32,
    pub prompt: String,
    pub quant: String,
    pub size_gb: f64,
    pub context_tested: u32,
    pub tags: Vec<String>,
    pub is_image: bool,
}

impl BenchmarkConfig {
    pub fn engine_name(&self) -> String {
        self.engine_override
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .map(ToString::to_string)
            .unwrap_or_else(|| self.backend.to_string())
    }

    pub fn record_key_model_id(&self) -> &str {
        if self.model.trim().is_empty() {
            self.display_name.as_str()
        } else {
            self.model.as_str()
        }
    }
}

#[derive(Default)]
struct HwAccumulator {
    peak_mem_gb: f64,
    power_sum: f64,
    power_count: u64,
}

impl HwAccumulator {
    fn record(&mut self, snap: &HardwareSnapshot) {
        let used_bytes = snap.mem_used_bytes.saturating_add(snap.vram_used_bytes);
        let mem_gb = used_bytes as f64 / BYTES_PER_GIB;
        if mem_gb.is_finite() && mem_gb > self.peak_mem_gb {
            self.peak_mem_gb = mem_gb;
        }
        if let Some(power_w) = snap.gpu_power_w
            && power_w.is_finite()
            && power_w > 0.0
        {
            self.power_sum += power_w;
            self.power_count += 1;
        }
    }

    fn avg_power_w(&self) -> f64 {
        if self.power_count > 0 {
            self.power_sum / self.power_count as f64
        } else {
            0.0
        }
    }
}

#[derive(Default)]
struct SseStats {
    ttft_ms: Option<f64>,
    delta_chunks: u32,
    usage_completion_tokens: Option<u32>,
    usage_prompt_tokens: Option<u32>,
    timings_decode_tps: Option<f64>,
    timings_prefill_tps: Option<f64>,
    timings_predicted_n: Option<u32>,
    timings_prompt_n: Option<u32>,
    timings_draft_accept_pct: Option<f64>,
    done: bool,
    finished: bool,
    failed: bool,
}

fn process_sse_line(line_bytes: &[u8], start: Instant, stats: &mut SseStats, protocol: RemoteProtocol) {
    let Ok(raw) = std::str::from_utf8(line_bytes) else {
        return;
    };
    let line = raw.trim();
    if line.is_empty() || line.starts_with(':') {
        return;
    }
    let Some(payload_raw) = line.strip_prefix("data:") else {
        return;
    };
    let payload = payload_raw.trim();
    if protocol == RemoteProtocol::OpenAi && payload == "[DONE]" {
        stats.done = true;
        return;
    }
    let Ok(value) = serde_json::from_str::<Value>(payload) else {
        return;
    };

    if !value["error"].is_null() || value["type"] == "error" {
        stats.failed = true;
        return;
    }
    if protocol != RemoteProtocol::OpenAi {
        use crate::sdk_bridge::{NormalizedEvent, parse_anthropic_sse_chunk, parse_gemini_chunk};
        let events = if protocol == RemoteProtocol::Anthropic {
            // The final usage event can precede message_stop.
            stats.done |= value["type"] == "message_stop";
            stats.failed |= matches!(value["delta"]["stop_reason"].as_str(), Some("refusal" | "error"));
            parse_anthropic_sse_chunk(&value)
        } else {
            if let Some(reason) = value["candidates"][0]["finishReason"].as_str() {
                stats.finished = matches!(reason, "STOP" | "MAX_TOKENS");
                stats.failed |= !stats.finished;
            }
            parse_gemini_chunk(&value)
        };
        for event in events {
            match event {
                NormalizedEvent::Text(t) | NormalizedEvent::Thinking(t) if !t.is_empty() => {
                    stats.ttft_ms.get_or_insert_with(|| start.elapsed().as_secs_f64() * 1000.0);
                    stats.delta_chunks = stats.delta_chunks.saturating_add(1);
                }
                NormalizedEvent::Usage { prompt_tokens, completion_tokens, .. } => {
                    let count = |n: u64| n.min(u32::MAX as u64) as u32;
                    stats.usage_prompt_tokens = prompt_tokens.map(count).or(stats.usage_prompt_tokens);
                    stats.usage_completion_tokens = completion_tokens.map(count).or(stats.usage_completion_tokens);
                }
                _ => {}
            }
        }
        return;
    }
    match value["choices"][0]["finish_reason"].as_str() {
        Some("error" | "content_filter" | "cancelled" | "canceled") => stats.failed = true,
        Some("stop" | "length" | "tool_calls" | "function_call") => stats.finished = true,
        _ => {}
    }
    if let Some(usage) = value.get("usage") {
        if let Some(ct) = usage.get("completion_tokens").and_then(Value::as_u64) {
            stats.usage_completion_tokens = Some(ct.min(u32::MAX as u64) as u32);
        }
        if let Some(pt) = usage.get("prompt_tokens").and_then(Value::as_u64) {
            stats.usage_prompt_tokens = Some(pt.min(u32::MAX as u64) as u32);
        }
    }

    if let Some(timings) = value.get("timings") {
        if let Some(pps) = timings.get("predicted_per_second").and_then(Value::as_f64)
            && pps.is_finite()
            && pps > 0.0
        {
            stats.timings_decode_tps = Some(pps);
        }
        if let Some(prps) = timings.get("prompt_per_second").and_then(Value::as_f64)
            && prps.is_finite()
            && prps > 0.0
        {
            stats.timings_prefill_tps = Some(prps);
        } else if let (Some(pn), Some(pms)) = (
            timings.get("prompt_n").and_then(Value::as_f64),
            timings.get("prompt_ms").and_then(Value::as_f64),
        ) && pn > 0.0
            && pms > 0.0
        {
            stats.timings_prefill_tps = Some((pn * 1000.0) / pms);
        }
        if let Some(pn) = timings.get("predicted_n").and_then(Value::as_u64)
            && pn > 0
        {
            stats.timings_predicted_n = Some(pn.min(u32::MAX as u64) as u32);
        }
        if let Some(pn) = timings.get("prompt_n").and_then(Value::as_u64)
            && pn > 0
        {
            stats.timings_prompt_n = Some(pn.min(u32::MAX as u64) as u32);
        }
        let d_off = timings
            .get("draft_n")
            .or_else(|| timings.get("drafts_offered"))
            .and_then(Value::as_f64)
            .unwrap_or(0.0);
        let d_acc = timings
            .get("draft_n_accepted")
            .or_else(|| timings.get("drafts_accepted"))
            .and_then(Value::as_f64)
            .unwrap_or(0.0);
        if d_off > 0.0 {
            stats.timings_draft_accept_pct = Some((d_acc / d_off) * 100.0);
        } else if let Some(pct) = timings
            .get("draft_accept_pct")
            .or_else(|| timings.get("mtp_accept_pct"))
            .and_then(Value::as_f64)
            && pct.is_finite()
            && pct > 0.0
        {
            stats.timings_draft_accept_pct = Some(pct);
        }
    }

    let delta_text = extract_delta_text(&value);
    if let Some(text) = delta_text
        && !text.is_empty()
    {
        if stats.ttft_ms.is_none() {
            stats.ttft_ms = Some(start.elapsed().as_secs_f64() * 1000.0);
        }
        stats.delta_chunks = stats.delta_chunks.saturating_add(1);
    }
}

fn validate_stream(stats: &SseStats) -> Result<(), String> {
    if stats.failed { return Err("The engine reported a benchmark error.".into()); }
    if !stats.done && !stats.finished {
        return Err("Benchmark stream ended without a completion marker.".into());
    }
    Ok(())
}

#[test]
fn partial_and_failed_benchmarks_cannot_count_as_passes() {
    let mut stats = SseStats::default();
    let mut feed = |row: &[u8]| {
        process_sse_line(row, Instant::now(), &mut stats, RemoteProtocol::OpenAi);
        validate_stream(&stats)
    };
    assert!(feed(br#"data: {"choices":[{"delta":{"content":"start"}}]}"#).is_err());
    assert!(feed(br#"data: {"choices":[{"finish_reason":"length"}]}"#).is_ok());
    assert!(feed(br#"data: {"error":{"message":"private"}}"#).is_err());
    assert!(!feed(b"data: [DONE]").unwrap_err().contains("private"));
}

fn extract_delta_text(value: &Value) -> Option<&str> {
    let choice = value.get("choices")?.as_array()?.first()?;
    if let Some(delta) = choice.get("delta") {
        if let Some(content) = delta.get("content").and_then(Value::as_str)
            && !content.is_empty()
        {
            return Some(content);
        }
        if let Some(reasoning) = delta.get("reasoning_content").and_then(Value::as_str)
            && !reasoning.is_empty()
        {
            return Some(reasoning);
        }
        if let Some(reasoning) = delta.get("reasoning").and_then(Value::as_str)
            && !reasoning.is_empty()
        {
            return Some(reasoning);
        }
    }
    choice
        .get("text")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
}

fn sanitize_error(msg: &str, api_key: Option<&SecretString>) -> String {
    let mut out = msg.to_string();
    if let Some(secret) = api_key {
        let raw = secret.expose().trim();
        if !raw.is_empty() && out.contains(raw) {
            out = out.replace(raw, "[REDACTED]");
        }
    }
    out
}

fn extract_error_snippet(body: &str) -> String {
    let candidate = if let Ok(val) = serde_json::from_str::<Value>(body) {
        val.get("error")
            .and_then(|e| e.get("message").or(Some(e)))
            .and_then(Value::as_str)
            .map(ToString::to_string)
            .unwrap_or_default()
    } else {
        body.trim().to_string()
    };
    let single_line = candidate.split_whitespace().collect::<Vec<_>>().join(" ");
    single_line.chars().take(MAX_ERROR_SNIPPET_CHARS).collect()
}

pub async fn run_image_benchmark<F>(
    client: &reqwest::Client,
    cfg: &BenchmarkConfig,
    hw_sampler: F,
) -> Result<BenchmarkRecord, String>
where
    F: Fn() -> HardwareSnapshot + Send + Sync,
{
    let base = cfg.base_url.trim().trim_end_matches('/');
    if base.is_empty() {
        return Err("benchmark base_url cannot be empty".to_string());
    }
    if cfg.model.trim().is_empty() {
        return Err("benchmark model cannot be empty".to_string());
    }

    let url = format!("{base}/v1/images/generations");
    let body = json!({
        "model": cfg.model,
        "prompt": cfg.prompt,
        "size": "1024x1024",
        "response_format": "b64_json",
    });

    let mut req = client.post(&url).json(&body);
    if let Some(secret) = cfg.api_key.as_ref() {
        let raw = secret.expose().trim();
        if !raw.is_empty() {
            req = req.bearer_auth(raw);
        }
    }

    let mut hw = HwAccumulator::default();
    let start = Instant::now();
    hw.record(&hw_sampler());

    let response = req.send().await.map_err(|err| {
        sanitize_error(
            &format!("image benchmark request failed: {err}"),
            cfg.api_key.as_ref(),
        )
    })?;
    let status = response.status();
    let text = response.text().await.unwrap_or_default();
    let elapsed_s = start.elapsed().as_secs_f64();
    hw.record(&hw_sampler());

    if !status.is_success() {
        let snippet = extract_error_snippet(&text);
        let msg = if snippet.is_empty() {
            format!("image benchmark HTTP {} from {}", status.as_u16(), cfg.backend)
        } else {
            format!(
                "image benchmark HTTP {} from {}: {}",
                status.as_u16(),
                cfg.backend,
                snippet
            )
        };
        return Err(sanitize_error(&msg, cfg.api_key.as_ref()));
    }

    let parsed: Value = serde_json::from_str(&text)
        .map_err(|err| format!("image benchmark invalid JSON: {err}"))?;
    let has_image = parsed
        .get("data")
        .and_then(Value::as_array)
        .and_then(|a| a.first())
        .is_some_and(|item| {
            item.get("b64_json").and_then(Value::as_str).is_some_and(|s| !s.is_empty())
                || item.get("url").and_then(Value::as_str).is_some_and(|s| !s.is_empty())
        });
    if !has_image {
        return Err("image benchmark response contained no image data".to_string());
    }

    Ok(BenchmarkRecord {
        engine: cfg.engine_name(),
        model_id: cfg.model.clone(),
        display_name: if cfg.display_name.trim().is_empty() {
            cfg.model.clone()
        } else {
            cfg.display_name.clone()
        },
        quant: if cfg.quant.trim().is_empty() {
            "IMAGE-GEN".to_string()
        } else {
            cfg.quant.clone()
        },
        size_gb: cfg.size_gb,
        context_tested: cfg.context_tested,
        total_tokens: 0,
        decode_tok_s: 0.0,
        prefill_tok_s: 0.0,
        ttft_ms: elapsed_s * 1000.0,
        elapsed_s,
        draft_accept_pct: 0.0,
        peak_mem_gb: hw.peak_mem_gb,
        avg_power_w: hw.avg_power_w(),
        tok_per_w: 0.0,
        joules_per_tok: 0.0,
        status: "PASSED".to_string(),
        error: format!("1024x1024 image in {elapsed_s:.1}s"),
        tags: cfg.tags.clone(),
        last_tested: chrono::Local::now().to_rfc3339(),
    })
}

pub async fn run_streaming_benchmark<F>(
    client: &reqwest::Client,
    cfg: &BenchmarkConfig,
    hw_sampler: F,
) -> Result<BenchmarkRecord, String>
where
    F: Fn() -> HardwareSnapshot + Send + Sync,
{
    run_benchmark_for_node(client, cfg, None, hw_sampler).await
}

pub(crate) async fn run_benchmark_for_node<F>(
    client: &reqwest::Client,
    cfg: &BenchmarkConfig,
    remote: Option<&RemoteNode>,
    hw_sampler: F,
) -> Result<BenchmarkRecord, String>
where
    F: Fn() -> HardwareSnapshot + Send + Sync,
{
    if cfg.is_image {
        return run_image_benchmark(client, cfg, hw_sampler).await;
    }

    let base = cfg.base_url.trim().trim_end_matches('/');
    if base.is_empty() {
        return Err("benchmark base_url cannot be empty".to_string());
    }
    if cfg.model.trim().is_empty() {
        return Err("benchmark model cannot be empty".to_string());
    }

    let protocol = remote.map(RemoteNode::effective_protocol).unwrap_or_default();
    let mut body = json!({
        "model": cfg.model,
        "messages": [{ "role": "user", "content": cfg.prompt }],
        "stream": true,
        "max_tokens": cfg.max_tokens,
    });
    let key = cfg.api_key.as_ref().map(|k| k.expose().trim()).filter(|k| !k.is_empty());
    let req = match (protocol, remote) {
        (RemoteProtocol::Anthropic, Some(_)) => {
            let payload = crate::sdk_bridge::openai_req_to_anthropic(&body, &cfg.model);
            let mut req = client.post(format!("{base}/v1/messages"))
                .header("anthropic-version", "2023-06-01").json(&payload);
            if let Some(k) = key { req = req.header("x-api-key", k); }
            req
        }
        (RemoteProtocol::Gemini, Some(node)) => {
            let root = crate::sdk_bridge::gemini_api_root(node);
            let model = cfg.model.strip_prefix("models/").unwrap_or(&cfg.model);
            let url = format!("{root}/v1beta/models/{model}:streamGenerateContent?alt=sse");
            let mut req = client.post(url).json(&crate::sdk_bridge::openai_req_to_gemini(&body));
            if let Some(k) = key { req = req.header("x-goog-api-key", k); }
            req
        }
        _ => {
            let url = remote.map(|node| node.openai_endpoint_url("chat/completions"))
                .unwrap_or_else(|| format!("{base}/v1/chat/completions"));
            if remote.is_none() { body["temperature"] = json!(0.0); }
            body["stream_options"] = json!({"include_usage": true});
            if let Some(obj) = body.as_object_mut() {
                crate::router::normalize_openai_limit(&url, obj);
            }
            let mut req = client.post(url).json(&body);
            if let Some(k) = key { req = req.bearer_auth(k); }
            req
        }
    }.timeout(Duration::from_secs(300));

    let mut hw = HwAccumulator::default();
    let start = Instant::now();
    let mut last_sample = start;
    if remote.is_none() { hw.record(&hw_sampler()); }

    let response = req
        .send()
        .await
        .map_err(|err| sanitize_error(&format!("benchmark request failed: {err}"), cfg.api_key.as_ref()))?;

    let status = response.status();
    if !status.is_success() {
        let err_body = response.text().await.unwrap_or_default();
        let snippet = extract_error_snippet(&err_body);
        let msg = if snippet.is_empty() {
            format!("benchmark HTTP {} from {}", status.as_u16(), cfg.backend)
        } else {
            format!(
                "benchmark HTTP {} from {}: {}",
                status.as_u16(),
                cfg.backend,
                snippet
            )
        };
        return Err(sanitize_error(&msg, cfg.api_key.as_ref()));
    }

    let mut stream = response.bytes_stream();
    let mut line_buf: Vec<u8> = Vec::new();
    let mut stats = SseStats::default();

    while let Some(chunk_res) = stream.next().await {
        let chunk = chunk_res.map_err(|err| {
            sanitize_error(
                &format!("benchmark stream read failed: {err}"),
                cfg.api_key.as_ref(),
            )
        })?;
        line_buf.extend_from_slice(&chunk);

        while let Some(pos) = line_buf.iter().position(|&b| b == b'\n') {
            let line = line_buf.drain(..=pos).collect::<Vec<u8>>();
            let trimmed = line
                .strip_suffix(b"\n")
                .unwrap_or(&line);
            let trimmed = trimmed
                .strip_suffix(b"\r")
                .unwrap_or(trimmed);
            process_sse_line(trimmed, start, &mut stats, protocol);
            if stats.failed || stats.done {
                break;
            }
        }

        if last_sample.elapsed() >= HW_SAMPLE_INTERVAL {
            if remote.is_none() { hw.record(&hw_sampler()); }
            last_sample = Instant::now();
        }

        if stats.failed || stats.done {
            break;
        }
    }

    if !stats.done && !line_buf.is_empty() {
        let trimmed = line_buf.strip_suffix(b"\r").unwrap_or(&line_buf);
        process_sse_line(trimmed, start, &mut stats, protocol);
    }

    let elapsed_s = start.elapsed().as_secs_f64();
    if remote.is_none() { hw.record(&hw_sampler()); }

    validate_stream(&stats)?;
    let mut tags = cfg.tags.clone();
    if remote.is_some() { tags.push("REMOTE_HW_UNAVAILABLE".into()); }
    if stats.timings_predicted_n.is_none() && stats.usage_completion_tokens.is_none() {
        tags.push("CHUNK_COUNT".into());
        if stats.timings_decode_tps.is_none() { tags.push("CHUNK_RATE".into()); }
    }
    let total_tokens = stats
        .timings_predicted_n
        .or(stats.usage_completion_tokens)
        .unwrap_or(stats.delta_chunks);
    if total_tokens == 0 {
        return Err(format!(
            "benchmark stream from {} returned 0 tokens",
            cfg.backend
        ));
    }

    let ttft_ms = stats.ttft_ms.unwrap_or(0.0);
    let ttft_s = ttft_ms / 1000.0;

    let decode_tok_s = stats.timings_decode_tps.unwrap_or_else(|| {
        let decode_window = if ttft_ms > 0.0 && (elapsed_s - ttft_s) >= MIN_DECODE_WINDOW_S {
            elapsed_s - ttft_s
        } else {
            elapsed_s.max(1e-6)
        };
        total_tokens as f64 / decode_window
    });

    let prefill_tok_s = stats.timings_prefill_tps.unwrap_or_else(|| {
        match (stats.timings_prompt_n.or(stats.usage_prompt_tokens), ttft_ms) {
            (Some(prompt_tokens), t_ms) if prompt_tokens > 0 && t_ms > 0.0 => {
                prompt_tokens as f64 / (t_ms / 1000.0)
            }
            _ => 0.0,
        }
    });

    let draft_accept_pct = stats.timings_draft_accept_pct.unwrap_or(0.0);

    let peak_mem_gb = hw.peak_mem_gb;
    let avg_power_w = hw.avg_power_w();
    let tok_per_w = if avg_power_w > 0.0 && decode_tok_s > 0.0 {
        decode_tok_s / avg_power_w
    } else {
        0.0
    };
    let joules_per_tok = if avg_power_w > 0.0 && decode_tok_s > 0.0 {
        avg_power_w / decode_tok_s
    } else {
        0.0
    };

    Ok(BenchmarkRecord {
        engine: cfg.engine_name(),
        model_id: cfg.model.clone(),
        display_name: if cfg.display_name.trim().is_empty() {
            cfg.model.clone()
        } else {
            cfg.display_name.clone()
        },
        quant: cfg.quant.clone(),
        size_gb: cfg.size_gb,
        context_tested: if cfg.context_tested > 0 {
            cfg.context_tested
        } else {
            cfg.max_tokens
        },
        total_tokens,
        decode_tok_s,
        prefill_tok_s,
        ttft_ms,
        elapsed_s,
        draft_accept_pct,
        peak_mem_gb,
        avg_power_w,
        tok_per_w,
        joules_per_tok,
        status: "PASSED".to_string(),
        error: String::new(),
        tags,
        last_tested: chrono::Local::now().to_rfc3339(),
    })
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use axum::Router;
    use axum::body::Body;
    use axum::extract::State;
    use axum::http::{HeaderMap, StatusCode, header};
    use axum::response::Response;
    use axum::routing::post;
    use bytes::Bytes;
    use futures_util::stream;
    use tokio::net::TcpListener;
    use tokio::sync::Mutex;

    use super::*;

    fn sample_hw(mem_used_gib: f64, vram_used_gib: f64, power_w: f64) -> HardwareSnapshot {
        HardwareSnapshot {
            ts_epoch: 0.0,
            cpu_busy_pct: 10.0,
            cpu_freq_mhz: None,
            load_1m: 0.5,
            load_5m: 0.4,
            load_15m: 0.3,
            mem_total_bytes: (128.0 * BYTES_PER_GIB) as u64,
            mem_available_bytes: (64.0 * BYTES_PER_GIB) as u64,
            mem_free_bytes: (32.0 * BYTES_PER_GIB) as u64,
            mem_used_bytes: (mem_used_gib * BYTES_PER_GIB) as u64,
            cached_bytes: 0,
            buffers_bytes: 0,
            swap_total_bytes: 0,
            swap_used_bytes: 0,
            gpu_busy_pct: Some(90.0),
            vram_total_bytes: (32.0 * BYTES_PER_GIB) as u64,
            vram_used_bytes: (vram_used_gib * BYTES_PER_GIB) as u64,
            gtt_total_bytes: 0,
            gtt_used_bytes: 0,
            sclk_mhz: None,
            gpu_power_w: Some(power_w),
            vddgfx_mv: None,
            vddnb_mv: None,
            gpu_temp_c: None,
            cpu_temp_c: None,
            ram_temp_c: None,
            nvme_temp_c: None,
            ambient_temp_c: None,
            fans_rpm: Vec::new(),
            max_fan_rpm: None,
            disk_read_mb_s: 0.0,
            disk_write_mb_s: 0.0,
            net_rx_mb_s: 0.0,
            net_tx_mb_s: 0.0,
            zfs_arc: None,
            battery: None,
            sensors: Vec::new(),
        }
    }

    async fn spawn_server(router: Router) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            axum::serve(listener, router).await.unwrap();
        });
        format!("http://{addr}")
    }

    #[tokio::test]
    async fn remote_benchmarks_use_native_paths_and_never_sample_local_hardware() {
        use axum::Json;
        let app = Router::new()
            .route("/v1/messages", post(|headers: HeaderMap, Json(body): Json<Value>| async move {
                assert_eq!(headers["x-api-key"], "fixture");
                assert_eq!(headers["anthropic-version"], "2023-06-01");
                assert_eq!(body["max_tokens"], 16);
                assert_eq!(body["stream"], true);
                concat!(
                    r#"data: {"type":"content_block_delta","delta":{"type":"text_delta","text":"hi"}}"#, "\n",
                    r#"data: {"type":"message_delta","usage":{"output_tokens":3},"delta":{"stop_reason":"end_turn"}}"#, "\n",
                    r#"data: {"type":"message_stop"}"#,
                )
            }))
            .route("/v1beta/models/{action}", post(|headers: HeaderMap, uri: axum::http::Uri, Json(body): Json<Value>| async move {
                assert_eq!(headers["x-goog-api-key"], "fixture");
                assert_eq!(uri, "/v1beta/models/test:streamGenerateContent?alt=sse");
                assert_eq!(body["generationConfig"]["maxOutputTokens"], 16);
                assert_eq!(body["contents"][0]["parts"][0]["text"], "hi");
                r#"data: {"candidates":[{"content":{"parts":[{"text":"hi"}]},"finishReason":"STOP"}],"usageMetadata":{"candidatesTokenCount":4}}"#
            }))
            .route("/v1beta/openai/chat/completions", post(|headers: HeaderMap| async move {
                assert_eq!(headers["authorization"], "Bearer fixture");
                "data: {\"choices\":[{\"delta\":{\"content\":\"hi\"}}],\"usage\":{\"completion_tokens\":5}}\ndata: [DONE]"
            }));
        let root = spawn_server(app).await;
        for (protocol, suffix, tokens) in [
            (RemoteProtocol::Anthropic, "/v1", 3),
            (RemoteProtocol::Gemini, "/v1beta", 4),
            (RemoteProtocol::OpenAi, "/v1beta/openai", 5),
        ] {
            let node = RemoteNode { name: "fixture".into(), url: format!("{root}{suffix}"),
                ephemeral: false, api_key_env: None, protocol };
            let cfg = BenchmarkConfig {
                model: "test".into(), display_name: "test".into(), backend: BackendKind::Remote,
                engine_override: None, base_url: node.api_base_url(), api_key: Some(SecretString::new("fixture")),
                max_tokens: 16, prompt: "hi".into(), quant: String::new(), size_gb: 0.0,
                context_tested: 16, tags: Vec::new(), is_image: false,
            };
            let result = run_benchmark_for_node(&reqwest::Client::new(), &cfg, Some(&node),
                || panic!("remote benchmark sampled local hardware")).await.unwrap();
            assert_eq!(result.total_tokens, tokens);
            assert_eq!(result.avg_power_w, 0.0);
            assert!(result.tags.iter().any(|t| t == "REMOTE_HW_UNAVAILABLE"));
        }
    }

    #[test]
    fn native_benchmarks_reject_partial_and_refused_streams() {
        for (protocol, row) in [
            (RemoteProtocol::Anthropic, r#"data: {"type":"message_delta","delta":{"stop_reason":"end_turn"}}"#),
            (RemoteProtocol::Gemini, r#"data: {"candidates":[{"finishReason":"SAFETY"}]}"#),
            (RemoteProtocol::Anthropic, r#"data: {"type":"error","error":{"message":"overloaded"}}"#),
        ] {
            let mut stats = SseStats::default();
            process_sse_line(row.as_bytes(), Instant::now(), &mut stats, protocol);
            assert!(validate_stream(&stats).is_err());
        }
    }

    #[tokio::test]
    async fn streaming_benchmark_handles_split_chunks_and_computes_metrics() {
        #[derive(Clone)]
        struct TestState {
            seen_auth: Arc<Mutex<Option<String>>>,
        }

        async fn handler(State(st): State<TestState>, headers: HeaderMap) -> Response {
            let auth = headers
                .get(header::AUTHORIZATION)
                .and_then(|v| v.to_str().ok())
                .map(ToString::to_string);
            *st.seen_auth.lock().await = auth;

            let chunks: Vec<(u64, &'static str)> = vec![
                // Split mid-line across two SSE chunks.
                (25, "data: {\"choices\":[{\"delta\":{\"con"),
                (0, "tent\":\"Hello\"}}]}\n\n: keep-alive\n\n"),
                // Reasoning delta counts as token output too.
                (
                    30,
                    "data: {\"choices\":[{\"delta\":{\"reasoning_content\":\"think\"}}]}\n\n",
                ),
                // Non-JSON line ignored cleanly.
                (0, "data: not-json\n\n"),
                // Final chunk with usage and [DONE].
                (
                    25,
                    "data: {\"choices\":[{\"delta\":{\"content\":\" world\"}}],\"usage\":{\"prompt_tokens\":16,\"completion_tokens\":8}}\n\ndata: [DONE]\n\n",
                ),
            ];

            let body_stream = stream::unfold(chunks.into_iter(), |mut iter| async move {
                let (delay_ms, payload) = iter.next()?;
                if delay_ms > 0 {
                    tokio::time::sleep(Duration::from_millis(delay_ms)).await;
                }
                Some((Ok::<Bytes, std::io::Error>(Bytes::from_static(payload.as_bytes())), iter))
            });

            Response::builder()
                .status(StatusCode::OK)
                .header(header::CONTENT_TYPE, "text/event-stream")
                .body(Body::from_stream(body_stream))
                .unwrap()
        }

        let st = TestState {
            seen_auth: Arc::new(Mutex::new(None)),
        };
        let router = Router::new()
            .route("/v1/chat/completions", post(handler))
            .with_state(st.clone());
        let base_url = spawn_server(router).await;

        let sample_idx = AtomicUsize::new(0);
        let cfg = BenchmarkConfig {
            model: "qwen-test".to_string(),
            display_name: "Qwen Test".to_string(),
            backend: BackendKind::Unsloth,
            engine_override: None,
            base_url,
            api_key: Some(SecretString::new("sk-top-secret-999")),
            max_tokens: 64,
            prompt: "Count slowly".to_string(),
            quant: "Q4_K_XL".to_string(),
            size_gb: 12.0,
            context_tested: 4096,
            tags: Vec::new(),
            is_image: false,
        };

        let client = reqwest::Client::new();
        let rec = run_streaming_benchmark(&client, &cfg, || {
            let idx = sample_idx.fetch_add(1, Ordering::AcqRel);
            if idx == 0 {
                sample_hw(20.0, 4.0, 40.0)
            } else {
                sample_hw(22.0, 6.0, 60.0)
            }
        })
        .await
        .unwrap();

        assert_eq!(
            st.seen_auth.lock().await.as_deref(),
            Some("Bearer sk-top-secret-999")
        );
        assert_eq!(rec.engine, "unsloth");
        assert_eq!(rec.model_id, "qwen-test");
        assert_eq!(rec.context_tested, 4096);
        assert_eq!(rec.total_tokens, 8);
        assert_eq!(rec.status, "PASSED");
        assert!(rec.ttft_ms >= 20.0, "ttft_ms={}", rec.ttft_ms);
        assert!(rec.elapsed_s >= 0.07, "elapsed_s={}", rec.elapsed_s);
        assert!(rec.decode_tok_s > 0.0, "decode_tok_s={}", rec.decode_tok_s);
        assert!(rec.prefill_tok_s > 0.0, "prefill_tok_s={}", rec.prefill_tok_s);
        assert!((rec.peak_mem_gb - 28.0).abs() < 1e-6, "peak_mem_gb={}", rec.peak_mem_gb);
        assert!((rec.avg_power_w - 50.0).abs() < 1e-6, "avg_power_w={}", rec.avg_power_w);
        assert!((rec.tok_per_w - (rec.decode_tok_s / 50.0)).abs() < 1e-6);
        assert!((rec.joules_per_tok - (50.0 / rec.decode_tok_s)).abs() < 1e-6);
        assert!(!rec.last_tested.is_empty());
    }

    #[tokio::test]
    async fn streaming_benchmark_counts_deltas_without_usage_and_omits_empty_auth() {
        #[derive(Clone)]
        struct TestState {
            had_auth: Arc<Mutex<bool>>,
        }

        async fn handler(State(st): State<TestState>, headers: HeaderMap) -> Response {
            *st.had_auth.lock().await = headers.contains_key(header::AUTHORIZATION);
            let sse = concat!(
                "data: {\"choices\":[{\"text\":\"a\"}]}\n\n",
                "data: {\"choices\":[{\"delta\":{\"content\":\"\"}}]}\n\n",
                "data: {\"choices\":[{\"delta\":{\"content\":\"b\"}}]}\n\n",
                "data: {\"choices\":[{\"delta\":{\"content\":\"c\"}}]}\n\n",
                "data: [DONE]\n\n",
            );
            Response::builder()
                .status(StatusCode::OK)
                .header(header::CONTENT_TYPE, "text/event-stream")
                .body(Body::from(sse))
                .unwrap()
        }

        let st = TestState {
            had_auth: Arc::new(Mutex::new(true)),
        };
        let router = Router::new()
            .route("/v1/chat/completions", post(handler))
            .with_state(st.clone());
        let base_url = spawn_server(router).await;

        let cfg = BenchmarkConfig {
            model: "local-test".to_string(),
            display_name: String::new(),
            backend: BackendKind::LlamaServer,
            engine_override: None,
            base_url,
            api_key: Some(SecretString::new("   ")),
            max_tokens: 16,
            prompt: "hi".to_string(),
            quant: String::new(),
            size_gb: 0.0,
            context_tested: 0,
            tags: Vec::new(),
            is_image: false,
        };

        let rec = run_streaming_benchmark(&reqwest::Client::new(), &cfg, || {
            sample_hw(10.0, 2.0, 25.0)
        })
        .await
        .unwrap();

        assert!(!*st.had_auth.lock().await);
        assert_eq!(rec.total_tokens, 3);
        assert_eq!(rec.prefill_tok_s, 0.0);
        assert!((rec.peak_mem_gb - 12.0).abs() < 1e-6);
    }

    #[tokio::test]
    async fn streaming_benchmark_counts_ollama_reasoning_delta_and_ttft() {
        async fn handler() -> Response {
            let chunks: Vec<(u64, &'static str)> = vec![
                (25, "data: {\"choices\":[{\"delta\":{\"content\":\"\",\"reasoning\":\"Okay\"}}]}\n\n"),
                (10, "data: {\"choices\":[{\"delta\":{\"content\":\"\",\"reasoning\":\", let's\"}}]}\n\n"),
                (10, "data: {\"choices\":[{\"delta\":{\"content\":\"\",\"reasoning\":\" check\"}}]}\n\ndata: [DONE]\n\n"),
            ];
            let body_stream = stream::unfold(chunks.into_iter(), |mut iter| async move {
                let (delay_ms, payload) = iter.next()?;
                tokio::time::sleep(Duration::from_millis(delay_ms)).await;
                Some((
                    Ok::<Bytes, std::io::Error>(Bytes::from_static(payload.as_bytes())),
                    iter,
                ))
            });
            Response::builder()
                .status(StatusCode::OK)
                .header(header::CONTENT_TYPE, "text/event-stream")
                .body(Body::from_stream(body_stream))
                .unwrap()
        }

        let router = Router::new().route("/v1/chat/completions", post(handler));
        let base_url = spawn_server(router).await;

        let cfg = BenchmarkConfig {
            model: "qwen3:14b".to_string(),
            display_name: String::new(),
            backend: BackendKind::Ollama,
            engine_override: None,
            base_url,
            api_key: None,
            max_tokens: 32,
            prompt: "think".to_string(),
            quant: String::new(),
            size_gb: 0.0,
            context_tested: 0,
            tags: Vec::new(),
            is_image: false,
        };

        let rec = run_streaming_benchmark(&reqwest::Client::new(), &cfg, || {
            sample_hw(12.0, 0.0, 30.0)
        })
        .await
        .unwrap();

        assert_eq!(rec.total_tokens, 3);
        assert!(rec.ttft_ms >= 20.0, "ttft_ms={}", rec.ttft_ms);
        assert!(rec.decode_tok_s > 0.0, "decode_tok_s={}", rec.decode_tok_s);
        assert!((rec.peak_mem_gb - 12.0).abs() < 1e-6);
    }

    #[tokio::test]
    async fn streaming_benchmark_handles_non_2xx_and_scrubs_secret() {
        async fn handler() -> Response {
            let body = json!({
                "error": { "message": "invalid key sk-echoed-secret-123" }
            })
            .to_string();
            Response::builder()
                .status(StatusCode::UNAUTHORIZED)
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(body))
                .unwrap()
        }

        let router = Router::new().route("/v1/chat/completions", post(handler));
        let base_url = spawn_server(router).await;

        let cfg = BenchmarkConfig {
            model: "test-model".to_string(),
            display_name: String::new(),
            backend: BackendKind::Unsloth,
            engine_override: None,
            base_url,
            api_key: Some(SecretString::new("sk-echoed-secret-123")),
            max_tokens: 32,
            prompt: "hi".to_string(),
            quant: String::new(),
            size_gb: 0.0,
            context_tested: 0,
            tags: Vec::new(),
            is_image: false,
        };

        let err = run_streaming_benchmark(&reqwest::Client::new(), &cfg, || {
            sample_hw(1.0, 0.0, 0.0)
        })
        .await
        .unwrap_err();

        assert!(err.contains("401"), "err={err}");
        assert!(err.contains("[REDACTED]"), "err={err}");
        assert!(!err.contains("sk-echoed-secret-123"), "secret leaked in {err}");
    }

    #[tokio::test]
    async fn streaming_benchmark_handles_transport_failure() {
        let cfg = BenchmarkConfig {
            model: "test-model".to_string(),
            display_name: String::new(),
            backend: BackendKind::Ollama,
            engine_override: None,
            base_url: "http://127.0.0.1:1".to_string(),
            api_key: None,
            max_tokens: 16,
            prompt: "hi".to_string(),
            quant: String::new(),
            size_gb: 0.0,
            context_tested: 0,
            tags: Vec::new(),
            is_image: false,
        };

        let err = run_streaming_benchmark(&reqwest::Client::new(), &cfg, || {
            sample_hw(1.0, 0.0, 0.0)
        })
        .await
        .unwrap_err();
        assert!(err.contains("benchmark request failed"), "err={err}");
    }

    #[tokio::test]
    async fn streaming_benchmark_prefers_engine_timings_and_draft_accept_pct() {
        async fn handler() -> Response {
            let sse = concat!(
                "data: {\"choices\":[{\"delta\":{\"content\":\"hi\"}}]}\n\n",
                "data: {\"choices\":[{\"delta\":{\"content\":\"!\"}}],\"usage\":{\"prompt_tokens\":20,\"completion_tokens\":64},\"timings\":{\"predicted_per_second\":61.8,\"prompt_per_second\":119.0,\"predicted_n\":256,\"prompt_n\":40,\"draft_n\":100,\"draft_n_accepted\":56}}\n\n",
                "data: [DONE]\n\n",
            );
            Response::builder()
                .status(StatusCode::OK)
                .header(header::CONTENT_TYPE, "text/event-stream")
                .body(Body::from(sse))
                .unwrap()
        }

        let router = Router::new().route("/v1/chat/completions", post(handler));
        let base_url = spawn_server(router).await;

        let cfg = BenchmarkConfig {
            model: "qwen4-35b-a3b-ultra".to_string(),
            display_name: "qwen4-strata".to_string(),
            backend: BackendKind::Strata,
            engine_override: None,
            base_url,
            api_key: None,
            max_tokens: 256,
            prompt: "hi".to_string(),
            quant: "ULTRA".to_string(),
            size_gb: 47.75,
            context_tested: 131072,
            tags: vec!["STRATA".to_string()],
            is_image: false,
        };

        let rec = run_streaming_benchmark(&reqwest::Client::new(), &cfg, || {
            sample_hw(50.0, 4.0, 100.0)
        })
        .await
        .unwrap();

        assert_eq!(rec.total_tokens, 256);
        assert!((rec.decode_tok_s - 61.8).abs() < 0.01);
        assert!((rec.prefill_tok_s - 119.0).abs() < 0.01);
        assert!((rec.draft_accept_pct - 56.0).abs() < 0.01);
        assert_eq!(rec.context_tested, 131072);
        assert_eq!(rec.quant, "ULTRA");
        assert!((rec.size_gb - 47.75).abs() < 0.01);
    }
}
