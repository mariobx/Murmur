use std::collections::{BTreeMap, HashSet};

use chrono::{DateTime, Utc};
#[cfg(not(target_arch = "wasm32"))]
use rusqlite::types::Value as SqlValue;
#[cfg(not(target_arch = "wasm32"))]
use rusqlite::{Connection, Row, params, params_from_iter};
use serde::{Deserialize, Serialize};
use serde_json::Value as JsonValue;

use crate::error::CoreResult;
#[cfg(not(target_arch = "wasm32"))]
use crate::store::TelemetryStore;

const DEFAULT_TRACE_LIMIT: usize = 100;
const MAX_TRACE_LIMIT: usize = 500;
const PREVIEW_MAX_CHARS: usize = 140;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CloudPriceTier {
    pub id: String,
    pub label: String,
    pub input_per_1m_usd: f64,
    pub output_per_1m_usd: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CloudSavingsEstimate {
    pub tier_id: String,
    pub label: String,
    pub input_per_1m_usd: f64,
    pub output_per_1m_usd: f64,
    pub estimated_usd: f64,
}

pub fn default_cloud_price_tiers() -> Vec<CloudPriceTier> {
    vec![
        CloudPriceTier {
            id: "haiku".to_string(),
            label: "Haiku ($0.10/$0.50)".to_string(),
            input_per_1m_usd: 0.10,
            output_per_1m_usd: 0.50,
        },
        CloudPriceTier {
            id: "kimi_k25".to_string(),
            label: "Kimi K2.5 ($0.60/$2.50)".to_string(),
            input_per_1m_usd: 0.60,
            output_per_1m_usd: 2.50,
        },
        CloudPriceTier {
            id: "sonnet".to_string(),
            label: "Sonnet ($3/$15)".to_string(),
            input_per_1m_usd: 3.00,
            output_per_1m_usd: 15.00,
        },
        CloudPriceTier {
            id: "opus".to_string(),
            label: "Opus ($15/$75)".to_string(),
            input_per_1m_usd: 15.00,
            output_per_1m_usd: 75.00,
        },
    ]
}

pub fn estimate_cloud_cost_usd(
    prompt_tokens: u64,
    completion_tokens: u64,
    input_per_1m_usd: f64,
    output_per_1m_usd: f64,
) -> f64 {
    (prompt_tokens as f64 / 1_000_000.0) * input_per_1m_usd
        + (completion_tokens as f64 / 1_000_000.0) * output_per_1m_usd
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct LlmSpanRecord {
    pub span_id: String,
    pub trace_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_span_id: Option<String>,
    pub span_name: String,
    pub span_kind: String,
    pub project_name: String,
    pub started_at_ms: i64,
    pub ended_at_ms: i64,
    pub latency_ms: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ttft_ms: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decode_tps: Option<f64>,
    pub node: String,
    pub provider: String,
    pub model: String,
    pub asked_model: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status_code: Option<u16>,
    pub status_ok: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error_message: Option<String>,
    pub prompt_tokens: u64,
    pub completion_tokens: u64,
    pub reasoning_tokens: u64,
    pub total_tokens: u64,
    pub input_messages_json: String,
    pub output_content: String,
    pub reasoning_content: String,
    pub tool_calls_json: String,
    pub attributes_json: String,
    pub source: String,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct LlmSpanSummary {
    pub span_id: String,
    pub trace_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_span_id: Option<String>,
    pub span_name: String,
    pub span_kind: String,
    pub project_name: String,
    pub started_at_ms: i64,
    pub ended_at_ms: i64,
    pub latency_ms: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ttft_ms: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decode_tps: Option<f64>,
    pub node: String,
    pub provider: String,
    pub model: String,
    pub asked_model: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status_code: Option<u16>,
    pub status_ok: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error_message: Option<String>,
    pub prompt_tokens: u64,
    pub completion_tokens: u64,
    pub reasoning_tokens: u64,
    pub total_tokens: u64,
    pub has_reasoning: bool,
    pub has_tool_calls: bool,
    pub source: String,
    pub input_preview: String,
    pub output_preview: String,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct TraceFacets {
    pub nodes: Vec<String>,
    pub models: Vec<String>,
    pub projects: Vec<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct TraceFilter {
    pub node: Option<String>,
    pub model: Option<String>,
    pub project: Option<String>,
    /// `"ok"` | `"err"` | None
    pub status: Option<String>,
    pub q: Option<String>,
    pub since_ms: Option<i64>,
    pub min_latency_ms: Option<f64>,
    pub limit: Option<usize>,
    pub offset: Option<usize>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct TracesListResponse {
    pub total: usize,
    pub limit: usize,
    pub offset: usize,
    pub spans: Vec<LlmSpanSummary>,
    pub facets: TraceFacets,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct TraceHardwarePoint {
    pub ts_ms: i64,
    pub gpu_temp_c: f64,
    pub power_w: f64,
    pub gpu_busy_pct: f64,
    pub vram_used_gb: f64,
    pub gtt_used_gb: f64,
    pub total_mem_gb: f64,
    pub load_1m: f64,
    pub decode_tps: f64,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct TraceHardwareContext {
    pub sample_count: usize,
    pub avg_gpu_temp_c: f64,
    pub peak_gpu_temp_c: f64,
    pub avg_power_w: f64,
    pub peak_power_w: f64,
    pub avg_gpu_busy_pct: f64,
    pub peak_gpu_busy_pct: f64,
    pub avg_vram_used_gb: f64,
    pub avg_gtt_used_gb: f64,
    pub total_mem_gb: f64,
    pub avg_mem_used_pct: f64,
    pub avg_load_1m: f64,
    pub avg_decode_tps: f64,
    pub peak_decode_tps: f64,
    pub samples: Vec<TraceHardwarePoint>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct TraceDetailResponse {
    pub trace_id: String,
    pub spans: Vec<LlmSpanRecord>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hardware: Option<TraceHardwareContext>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct TraceBreakdownRow {
    pub key: String,
    pub calls: usize,
    pub error_calls: usize,
    pub error_rate_pct: f64,
    pub prompt_tokens: u64,
    pub completion_tokens: u64,
    pub reasoning_tokens: u64,
    pub total_tokens: u64,
    pub avg_latency_ms: f64,
    pub p50_latency_ms: f64,
    pub avg_ttft_ms: f64,
    pub avg_decode_tps: f64,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct TraceTimeBucket {
    pub bucket_start_ms: i64,
    pub calls: usize,
    pub error_calls: usize,
    pub prompt_tokens: u64,
    pub completion_tokens: u64,
    pub reasoning_tokens: u64,
    pub avg_decode_tps: f64,
    pub avg_latency_ms: f64,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct TraceAnalyticsResponse {
    pub window: String,
    pub total_calls: usize,
    pub error_calls: usize,
    pub error_rate_pct: f64,
    pub prompt_tokens: u64,
    pub completion_tokens: u64,
    pub reasoning_tokens: u64,
    pub total_tokens: u64,
    pub p50_latency_ms: f64,
    pub p95_latency_ms: f64,
    pub p50_ttft_ms: f64,
    pub avg_decode_tps: f64,
    pub by_node: Vec<TraceBreakdownRow>,
    pub by_model: Vec<TraceBreakdownRow>,
    pub series: Vec<TraceTimeBucket>,
    pub cloud_savings: Vec<CloudSavingsEstimate>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TracePruneResponse {
    pub ok: bool,
    pub deleted: usize,
}

#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn init_trace_schema(conn: &Connection) -> CoreResult<()> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS llm_spans (
            span_id TEXT PRIMARY KEY,
            trace_id TEXT NOT NULL,
            parent_span_id TEXT,
            span_name TEXT NOT NULL DEFAULT 'ChatCompletion',
            span_kind TEXT NOT NULL DEFAULT 'LLM',
            project_name TEXT NOT NULL DEFAULT 'murmur',
            started_at_ms INTEGER NOT NULL,
            ended_at_ms INTEGER NOT NULL,
            latency_ms REAL NOT NULL DEFAULT 0.0,
            ttft_ms REAL,
            decode_tps REAL,
            node TEXT NOT NULL DEFAULT 'local',
            provider TEXT NOT NULL DEFAULT '',
            model TEXT NOT NULL DEFAULT '',
            asked_model TEXT NOT NULL DEFAULT '',
            status_code INTEGER,
            status_ok INTEGER NOT NULL DEFAULT 1,
            error_message TEXT,
            prompt_tokens INTEGER NOT NULL DEFAULT 0,
            completion_tokens INTEGER NOT NULL DEFAULT 0,
            reasoning_tokens INTEGER NOT NULL DEFAULT 0,
            total_tokens INTEGER NOT NULL DEFAULT 0,
            input_messages_json TEXT NOT NULL DEFAULT '[]',
            output_content TEXT NOT NULL DEFAULT '',
            reasoning_content TEXT NOT NULL DEFAULT '',
            tool_calls_json TEXT NOT NULL DEFAULT '[]',
            attributes_json TEXT NOT NULL DEFAULT '{}',
            source TEXT NOT NULL DEFAULT 'proxy'
        );
        CREATE INDEX IF NOT EXISTS idx_llm_spans_started ON llm_spans(started_at_ms DESC);
        CREATE INDEX IF NOT EXISTS idx_llm_spans_trace ON llm_spans(trace_id, started_at_ms ASC);
        CREATE INDEX IF NOT EXISTS idx_llm_spans_node ON llm_spans(node, started_at_ms DESC);
        CREATE INDEX IF NOT EXISTS idx_llm_spans_model ON llm_spans(model, started_at_ms DESC);
        CREATE INDEX IF NOT EXISTS idx_llm_spans_project ON llm_spans(project_name, started_at_ms DESC);
        CREATE VIRTUAL TABLE IF NOT EXISTS llm_spans_fts USING fts5(
            span_id UNINDEXED,
            model,
            node,
            project_name,
            input_text,
            reasoning_content,
            output_content,
            error_message,
            tokenize='unicode61'
        );",
    )?;
    Ok(())
}

fn extract_searchable_input_text(input_messages_json: &str) -> String {
    let trimmed = input_messages_json.trim();
    if trimmed.is_empty() || trimmed == "[]" {
        return String::new();
    }
    if let Ok(JsonValue::Array(msgs)) = serde_json::from_str::<JsonValue>(trimmed) {
        let mut out = String::new();
        for msg in msgs {
            if let Some(content) = msg.get("content").and_then(JsonValue::as_str)
                && !content.is_empty()
            {
                if !out.is_empty() {
                    out.push('\n');
                }
                out.push_str(content);
            }
        }
        if !out.is_empty() {
            return out;
        }
    }
    trimmed.to_string()
}

fn truncate_preview(s: &str, max_chars: usize) -> String {
    let single_line = s
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    let mut chars = single_line.chars();
    let taken: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        format!("{taken}…")
    } else {
        taken
    }
}

fn build_fts5_match_query(raw: &str) -> Option<String> {
    let tokens: Vec<String> = raw
        .split_whitespace()
        .filter_map(|part| {
            let cleaned: String = part
                .chars()
                .filter(|c| c.is_alphanumeric() || matches!(c, '_' | '-' | '.' | '/' | ':'))
                .collect();
            if cleaned.is_empty() {
                None
            } else {
                let escaped = cleaned.replace('"', "\"\"");
                Some(format!("\"{escaped}\"*"))
            }
        })
        .collect();
    if tokens.is_empty() {
        None
    } else {
        Some(tokens.join(" AND "))
    }
}

fn percentile_sorted(sorted: &[f64], pct: f64) -> f64 {
    if sorted.is_empty() {
        return 0.0;
    }
    let idx = ((sorted.len() - 1) as f64 * pct.clamp(0.0, 1.0)).round() as usize;
    sorted[idx.min(sorted.len() - 1)]
}

#[cfg(not(target_arch = "wasm32"))]
fn row_to_span_record(row: &Row<'_>) -> rusqlite::Result<LlmSpanRecord> {
    Ok(LlmSpanRecord {
        span_id: row.get(0)?,
        trace_id: row.get(1)?,
        parent_span_id: row.get(2)?,
        span_name: row.get(3)?,
        span_kind: row.get(4)?,
        project_name: row.get(5)?,
        started_at_ms: row.get(6)?,
        ended_at_ms: row.get(7)?,
        latency_ms: row.get(8)?,
        ttft_ms: row.get(9)?,
        decode_tps: row.get(10)?,
        node: row.get(11)?,
        provider: row.get(12)?,
        model: row.get(13)?,
        asked_model: row.get(14)?,
        status_code: row.get::<_, Option<i64>>(15)?.and_then(|v| u16::try_from(v).ok()),
        status_ok: row.get::<_, i64>(16)? != 0,
        error_message: row.get(17)?,
        prompt_tokens: row.get::<_, i64>(18)?.max(0) as u64,
        completion_tokens: row.get::<_, i64>(19)?.max(0) as u64,
        reasoning_tokens: row.get::<_, i64>(20)?.max(0) as u64,
        total_tokens: row.get::<_, i64>(21)?.max(0) as u64,
        input_messages_json: row.get(22)?,
        output_content: row.get(23)?,
        reasoning_content: row.get(24)?,
        tool_calls_json: row.get(25)?,
        attributes_json: row.get(26)?,
        source: row.get(27)?,
    })
}

fn record_to_summary(rec: &LlmSpanRecord) -> LlmSpanSummary {
    let input_text = extract_searchable_input_text(&rec.input_messages_json);
    let has_tool_calls = {
        let t = rec.tool_calls_json.trim();
        !t.is_empty() && t != "[]" && t != "null"
    };
    LlmSpanSummary {
        span_id: rec.span_id.clone(),
        trace_id: rec.trace_id.clone(),
        parent_span_id: rec.parent_span_id.clone(),
        span_name: rec.span_name.clone(),
        span_kind: rec.span_kind.clone(),
        project_name: rec.project_name.clone(),
        started_at_ms: rec.started_at_ms,
        ended_at_ms: rec.ended_at_ms,
        latency_ms: rec.latency_ms,
        ttft_ms: rec.ttft_ms,
        decode_tps: rec.decode_tps,
        node: rec.node.clone(),
        provider: rec.provider.clone(),
        model: rec.model.clone(),
        asked_model: rec.asked_model.clone(),
        status_code: rec.status_code,
        status_ok: rec.status_ok,
        error_message: rec.error_message.clone(),
        prompt_tokens: rec.prompt_tokens,
        completion_tokens: rec.completion_tokens,
        reasoning_tokens: rec.reasoning_tokens,
        total_tokens: rec.total_tokens,
        has_reasoning: !rec.reasoning_content.trim().is_empty(),
        has_tool_calls,
        source: rec.source.clone(),
        input_preview: truncate_preview(&input_text, PREVIEW_MAX_CHARS),
        output_preview: truncate_preview(&rec.output_content, PREVIEW_MAX_CHARS),
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn build_where_clause(filter: &TraceFilter) -> (String, Vec<SqlValue>) {
    let mut clauses: Vec<String> = Vec::new();
    let mut params: Vec<SqlValue> = Vec::new();

    if let Some(ref node) = filter.node {
        let n = node.trim();
        if !n.is_empty() && !n.eq_ignore_ascii_case("all") {
            clauses.push("LOWER(s.node) = LOWER(?)".to_string());
            params.push(SqlValue::Text(n.to_string()));
        }
    }
    if let Some(ref model) = filter.model {
        let m = model.trim();
        if !m.is_empty() && !m.eq_ignore_ascii_case("all") {
            clauses.push("(LOWER(s.model) = LOWER(?) OR LOWER(s.asked_model) = LOWER(?))".to_string());
            params.push(SqlValue::Text(m.to_string()));
            params.push(SqlValue::Text(m.to_string()));
        }
    }
    if let Some(ref project) = filter.project {
        let p = project.trim();
        if !p.is_empty() && !p.eq_ignore_ascii_case("all") {
            clauses.push("LOWER(s.project_name) = LOWER(?)".to_string());
            params.push(SqlValue::Text(p.to_string()));
        }
    }
    if let Some(ref status) = filter.status {
        match status.trim().to_ascii_lowercase().as_str() {
            "ok" | "success" => clauses.push("s.status_ok = 1".to_string()),
            "err" | "error" | "errors" | "failed" => clauses.push("s.status_ok = 0".to_string()),
            _ => {}
        }
    }
    if let Some(since_ms) = filter.since_ms
        && since_ms > 0
    {
        clauses.push("s.started_at_ms >= ?".to_string());
        params.push(SqlValue::Integer(since_ms));
    }
    if let Some(min_lat) = filter.min_latency_ms
        && min_lat.is_finite()
        && min_lat > 0.0
    {
        clauses.push("s.latency_ms >= ?".to_string());
        params.push(SqlValue::Real(min_lat));
    }
    if let Some(ref q) = filter.q {
        let trimmed = q.trim();
        if !trimmed.is_empty() {
            if let Some(fts_query) = build_fts5_match_query(trimmed) {
                clauses.push(
                    "s.span_id IN (SELECT span_id FROM llm_spans_fts WHERE llm_spans_fts MATCH ?)"
                        .to_string(),
                );
                params.push(SqlValue::Text(fts_query));
            } else {
                let like = format!("%{trimmed}%");
                clauses.push(
                    "(s.model LIKE ? OR s.node LIKE ? OR s.output_content LIKE ? OR s.reasoning_content LIKE ? OR s.input_messages_json LIKE ? OR IFNULL(s.error_message, '') LIKE ?)"
                        .to_string(),
                );
                for _ in 0..6 {
                    params.push(SqlValue::Text(like.clone()));
                }
            }
        }
    }

    let where_sql = if clauses.is_empty() {
        String::new()
    } else {
        format!("WHERE {}", clauses.join(" AND "))
    };
    (where_sql, params)
}

fn csv_escape(s: &str) -> String {
    if s.contains([',', '"', '\n', '\r']) {
        format!("\"{}\"", s.replace('"', "\"\""))
    } else {
        s.to_string()
    }
}

fn format_ts_iso(ms: i64) -> String {
    DateTime::<Utc>::from_timestamp_millis(ms)
        .map(|dt| dt.to_rfc3339())
        .unwrap_or_else(|| ms.to_string())
}

const SELECT_SPAN_COLUMNS: &str = "s.span_id, s.trace_id, s.parent_span_id, s.span_name, s.span_kind, \
     s.project_name, s.started_at_ms, s.ended_at_ms, s.latency_ms, s.ttft_ms, s.decode_tps, \
     s.node, s.provider, s.model, s.asked_model, s.status_code, s.status_ok, s.error_message, \
     s.prompt_tokens, s.completion_tokens, s.reasoning_tokens, s.total_tokens, \
     s.input_messages_json, s.output_content, s.reasoning_content, s.tool_calls_json, \
     s.attributes_json, s.source";

#[cfg(not(target_arch = "wasm32"))]
impl TelemetryStore {
    pub fn insert_llm_span(&mut self, span: &LlmSpanRecord) -> CoreResult<()> {
        self.insert_llm_spans_batch(std::slice::from_ref(span))
    }

    pub fn insert_llm_spans_batch(&mut self, spans: &[LlmSpanRecord]) -> CoreResult<()> {
        if spans.is_empty() {
            return Ok(());
        }
        let tx = self.conn.transaction()?;
        {
            let mut insert_span = tx.prepare_cached(
                "INSERT OR REPLACE INTO llm_spans (
                    span_id, trace_id, parent_span_id, span_name, span_kind, project_name,
                    started_at_ms, ended_at_ms, latency_ms, ttft_ms, decode_tps,
                    node, provider, model, asked_model, status_code, status_ok, error_message,
                    prompt_tokens, completion_tokens, reasoning_tokens, total_tokens,
                    input_messages_json, output_content, reasoning_content, tool_calls_json,
                    attributes_json, source
                ) VALUES (
                    ?1, ?2, ?3, ?4, ?5, ?6,
                    ?7, ?8, ?9, ?10, ?11,
                    ?12, ?13, ?14, ?15, ?16, ?17, ?18,
                    ?19, ?20, ?21, ?22,
                    ?23, ?24, ?25, ?26,
                    ?27, ?28
                )",
            )?;
            let mut del_fts = tx.prepare_cached("DELETE FROM llm_spans_fts WHERE span_id = ?1")?;
            let mut ins_fts = tx.prepare_cached(
                "INSERT INTO llm_spans_fts (
                    span_id, model, node, project_name, input_text,
                    reasoning_content, output_content, error_message
                ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            )?;

            for s in spans {
                let total_tokens = if s.total_tokens > 0 {
                    s.total_tokens
                } else {
                    s.prompt_tokens.saturating_add(s.completion_tokens)
                };
                let span_name = if s.span_name.trim().is_empty() {
                    "ChatCompletion"
                } else {
                    s.span_name.as_str()
                };
                let span_kind = if s.span_kind.trim().is_empty() {
                    "LLM"
                } else {
                    s.span_kind.as_str()
                };
                let project = if s.project_name.trim().is_empty() {
                    "murmur"
                } else {
                    s.project_name.as_str()
                };
                let node = if s.node.trim().is_empty() {
                    "local"
                } else {
                    s.node.as_str()
                };
                let source = if s.source.trim().is_empty() {
                    "proxy"
                } else {
                    s.source.as_str()
                };
                let input_json = if s.input_messages_json.trim().is_empty() {
                    "[]"
                } else {
                    s.input_messages_json.as_str()
                };
                let tool_json = if s.tool_calls_json.trim().is_empty() {
                    "[]"
                } else {
                    s.tool_calls_json.as_str()
                };
                let attrs_json = if s.attributes_json.trim().is_empty() {
                    "{}"
                } else {
                    s.attributes_json.as_str()
                };

                insert_span.execute(params![
                    s.span_id,
                    s.trace_id,
                    s.parent_span_id,
                    span_name,
                    span_kind,
                    project,
                    s.started_at_ms,
                    s.ended_at_ms,
                    s.latency_ms,
                    s.ttft_ms,
                    s.decode_tps,
                    node,
                    s.provider,
                    s.model,
                    s.asked_model,
                    s.status_code.map(i64::from),
                    i64::from(s.status_ok),
                    s.error_message,
                    s.prompt_tokens as i64,
                    s.completion_tokens as i64,
                    s.reasoning_tokens as i64,
                    total_tokens as i64,
                    input_json,
                    s.output_content,
                    s.reasoning_content,
                    tool_json,
                    attrs_json,
                    source,
                ])?;

                let input_text = extract_searchable_input_text(input_json);
                del_fts.execute(params![s.span_id])?;
                ins_fts.execute(params![
                    s.span_id,
                    s.model,
                    node,
                    project,
                    input_text,
                    s.reasoning_content,
                    s.output_content,
                    s.error_message.as_deref().unwrap_or(""),
                ])?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    pub fn llm_span_count(&self) -> CoreResult<usize> {
        let count: i64 = self
            .conn
            .query_row("SELECT COUNT(*) FROM llm_spans", [], |r| r.get(0))?;
        Ok(count.max(0) as usize)
    }

    pub fn query_traces(&self, filter: &TraceFilter) -> CoreResult<TracesListResponse> {
        let limit = filter
            .limit
            .unwrap_or(DEFAULT_TRACE_LIMIT)
            .clamp(1, MAX_TRACE_LIMIT);
        let offset = filter.offset.unwrap_or(0);
        let (where_sql, base_params) = build_where_clause(filter);

        let count_sql = format!("SELECT COUNT(*) FROM llm_spans s {where_sql}");
        let total: i64 = self
            .conn
            .query_row(&count_sql, params_from_iter(base_params.iter()), |r| {
                r.get(0)
            })?;

        let mut list_params = base_params;
        list_params.push(SqlValue::Integer(limit as i64));
        list_params.push(SqlValue::Integer(offset as i64));

        let list_sql = format!(
            "SELECT {SELECT_SPAN_COLUMNS} FROM llm_spans s {where_sql}
             ORDER BY s.started_at_ms DESC, s.span_id DESC
             LIMIT ? OFFSET ?"
        );
        let mut stmt = self.conn.prepare(&list_sql)?;
        let spans = stmt
            .query_map(params_from_iter(list_params.iter()), row_to_span_record)?
            .collect::<Result<Vec<_>, _>>()?
            .iter()
            .map(record_to_summary)
            .collect();

        let facets = self.query_trace_facets()?;
        Ok(TracesListResponse {
            total: total.max(0) as usize,
            limit,
            offset,
            spans,
            facets,
        })
    }

    fn query_trace_facets(&self) -> CoreResult<TraceFacets> {
        let collect_col = |sql: &str| -> CoreResult<Vec<String>> {
            let mut stmt = self.conn.prepare(sql)?;
            let rows = stmt
                .query_map([], |r| r.get::<_, String>(0))?
                .collect::<Result<Vec<_>, _>>()?;
            Ok(rows
                .into_iter()
                .filter(|s| !s.trim().is_empty())
                .collect())
        };
        Ok(TraceFacets {
            nodes: collect_col("SELECT DISTINCT node FROM llm_spans ORDER BY LOWER(node) ASC")?,
            models: collect_col("SELECT DISTINCT model FROM llm_spans ORDER BY LOWER(model) ASC")?,
            projects: collect_col(
                "SELECT DISTINCT project_name FROM llm_spans ORDER BY LOWER(project_name) ASC",
            )?,
        })
    }

    /// Returns trailing average `decode_tps` since `since_ms` keyed by `(node_lower, canonical_model_key)`
    /// for live fleet throttling visibility in `list_fleet`.
    pub fn recent_decode_tps_by_node_and_model(
        &self,
        since_ms: i64,
    ) -> CoreResult<(
        std::collections::HashMap<String, f64>,
        std::collections::HashMap<String, f64>,
    )> {
        let mut by_node: std::collections::HashMap<String, (f64, usize)> =
            std::collections::HashMap::new();
        let mut by_model: std::collections::HashMap<String, (f64, usize)> =
            std::collections::HashMap::new();
        let mut stmt = self.conn.prepare(
            "SELECT node, model, decode_tps FROM llm_spans
             WHERE started_at_ms >= ?1 AND status_ok = 1 AND decode_tps > 0.0",
        )?;
        let rows = stmt.query_map(params![since_ms], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, f64>(2)?,
            ))
        })?;
        for row in rows {
            let (node, model, tps) = row?;
            if !tps.is_finite() || tps <= 0.0 {
                continue;
            }
            let n_key = node.trim().to_ascii_lowercase();
            if !n_key.is_empty() {
                let e = by_node.entry(n_key).or_insert((0.0, 0));
                e.0 += tps;
                e.1 += 1;
            }
            let m_key = crate::orchestrator::canonical_model_key(&model);
            if !m_key.is_empty() {
                let e = by_model.entry(m_key).or_insert((0.0, 0));
                e.0 += tps;
                e.1 += 1;
            }
        }
        let node_avgs = by_node
            .into_iter()
            .filter(|(_, (_, c))| *c > 0)
            .map(|(k, (s, c))| (k, s / c as f64))
            .collect();
        let model_avgs = by_model
            .into_iter()
            .filter(|(_, (_, c))| *c > 0)
            .map(|(k, (s, c))| (k, s / c as f64))
            .collect();
        Ok((node_avgs, model_avgs))
    }

    pub fn get_trace_detail(&self, trace_id: &str) -> CoreResult<Option<TraceDetailResponse>> {
        let sql = format!(
            "SELECT {SELECT_SPAN_COLUMNS} FROM llm_spans s
             WHERE s.trace_id = ?1
             ORDER BY s.started_at_ms ASC, s.span_id ASC"
        );
        let mut stmt = self.conn.prepare(&sql)?;
        let spans = stmt
            .query_map(params![trace_id], row_to_span_record)?
            .collect::<Result<Vec<_>, _>>()?;
        if spans.is_empty() {
            return Ok(None);
        }

        let min_start = spans.iter().map(|s| s.started_at_ms).min().unwrap_or(0);
        let max_end = spans
            .iter()
            .map(|s| s.ended_at_ms.max(s.started_at_ms))
            .max()
            .unwrap_or(min_start);
        let hardware = self.correlate_hardware_window(min_start, max_end)?;

        Ok(Some(TraceDetailResponse {
            trace_id: trace_id.to_string(),
            spans,
            hardware,
        }))
    }

    fn correlate_hardware_window(
        &self,
        start_ms: i64,
        end_ms: i64,
    ) -> CoreResult<Option<TraceHardwareContext>> {
        let start_s = (start_ms as f64 / 1000.0) - 1.5;
        let end_s = (end_ms as f64 / 1000.0) + 1.5;

        let mut stmt = self.conn.prepare(
            "SELECT ts, gpu_temp, power_w, gpu_busy, vram_used_gb, gtt_used_gb,
                    total_mem_gb, load_1m, decode_tps
             FROM samples_raw
             WHERE ts >= ?1 AND ts <= ?2
             ORDER BY ts ASC
             LIMIT 120",
        )?;
        let mut points = stmt
            .query_map(params![start_s, end_s], |r| {
                Ok(TraceHardwarePoint {
                    ts_ms: (r.get::<_, f64>(0)? * 1000.0).round() as i64,
                    gpu_temp_c: r.get(1)?,
                    power_w: r.get(2)?,
                    gpu_busy_pct: r.get(3)?,
                    vram_used_gb: r.get(4)?,
                    gtt_used_gb: r.get(5)?,
                    total_mem_gb: r.get(6)?,
                    load_1m: r.get(7)?,
                    decode_tps: r.get(8)?,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;

        if points.is_empty() {
            // Fall back to nearest sample within ±5 seconds for very brief spans.
            let mid_s = ((start_ms + end_ms) as f64 / 2.0) / 1000.0;
            let mut near = self.conn.prepare(
                "SELECT ts, gpu_temp, power_w, gpu_busy, vram_used_gb, gtt_used_gb,
                        total_mem_gb, load_1m, decode_tps
                 FROM samples_raw
                 WHERE ts >= ?1 AND ts <= ?2
                 ORDER BY ABS(ts - ?3) ASC
                 LIMIT 1",
            )?;
            points = near
                .query_map(params![mid_s - 5.0, mid_s + 5.0, mid_s], |r| {
                    Ok(TraceHardwarePoint {
                        ts_ms: (r.get::<_, f64>(0)? * 1000.0).round() as i64,
                        gpu_temp_c: r.get(1)?,
                        power_w: r.get(2)?,
                        gpu_busy_pct: r.get(3)?,
                        vram_used_gb: r.get(4)?,
                        gtt_used_gb: r.get(5)?,
                        total_mem_gb: r.get(6)?,
                        load_1m: r.get(7)?,
                        decode_tps: r.get(8)?,
                    })
                })?
                .collect::<Result<Vec<_>, _>>()?;
        }

        if points.is_empty() {
            return Ok(None);
        }

        let n = points.len() as f64;
        let avg_gpu_temp_c = points.iter().map(|p| p.gpu_temp_c).sum::<f64>() / n;
        let peak_gpu_temp_c = points.iter().map(|p| p.gpu_temp_c).fold(0.0_f64, f64::max);
        let avg_power_w = points.iter().map(|p| p.power_w).sum::<f64>() / n;
        let peak_power_w = points.iter().map(|p| p.power_w).fold(0.0_f64, f64::max);
        let avg_gpu_busy_pct = points.iter().map(|p| p.gpu_busy_pct).sum::<f64>() / n;
        let peak_gpu_busy_pct = points
            .iter()
            .map(|p| p.gpu_busy_pct)
            .fold(0.0_f64, f64::max);
        let avg_vram_used_gb = points.iter().map(|p| p.vram_used_gb).sum::<f64>() / n;
        let avg_gtt_used_gb = points.iter().map(|p| p.gtt_used_gb).sum::<f64>() / n;
        let total_mem_gb = points
            .iter()
            .map(|p| p.total_mem_gb)
            .fold(0.0_f64, f64::max);
        let avg_mem_used_pct = if total_mem_gb > 0.0 {
            (((avg_vram_used_gb + avg_gtt_used_gb) / total_mem_gb) * 100.0).clamp(0.0, 100.0)
        } else {
            0.0
        };
        let avg_load_1m = points.iter().map(|p| p.load_1m).sum::<f64>() / n;
        let avg_decode_tps = points.iter().map(|p| p.decode_tps).sum::<f64>() / n;
        let peak_decode_tps = points.iter().map(|p| p.decode_tps).fold(0.0_f64, f64::max);

        // Downsample series gently if > 60 points.
        let samples = if points.len() > 60 {
            let step = (points.len() as f64 / 60.0).ceil() as usize;
            points.into_iter().step_by(step.max(1)).collect()
        } else {
            points
        };

        Ok(Some(TraceHardwareContext {
            sample_count: n as usize,
            avg_gpu_temp_c,
            peak_gpu_temp_c,
            avg_power_w,
            peak_power_w,
            avg_gpu_busy_pct,
            peak_gpu_busy_pct,
            avg_vram_used_gb,
            avg_gtt_used_gb,
            total_mem_gb,
            avg_mem_used_pct,
            avg_load_1m,
            avg_decode_tps,
            peak_decode_tps,
            samples,
        }))
    }

    pub fn query_trace_analytics(
        &self,
        window: &str,
        now_ms: i64,
    ) -> CoreResult<TraceAnalyticsResponse> {
        let normalized_win = match window.trim().to_ascii_lowercase().as_str() {
            "1h" => "1h",
            "24h" | "1d" => "24h",
            "7d" | "1w" => "7d",
            "all" | "" => "all",
            _ => "24h",
        };
        let (since_ms, default_bucket_ms): (Option<i64>, i64) = match normalized_win {
            "1h" => (Some(now_ms - 3_600_000), 300_000),      // 5m buckets
            "24h" => (Some(now_ms - 86_400_000), 3_600_000),  // 1h buckets
            "7d" => (Some(now_ms - 7 * 86_400_000), 21_600_000), // 6h buckets
            _ => (None, 86_400_000),                          // 1d buckets
        };

        struct AnalyticsRow {
            started_at_ms: i64,
            latency_ms: f64,
            ttft_ms: Option<f64>,
            decode_tps: Option<f64>,
            node: String,
            model: String,
            status_ok: bool,
            prompt_tokens: u64,
            completion_tokens: u64,
            reasoning_tokens: u64,
            total_tokens: u64,
        }

        let sql = if since_ms.is_some() {
            "SELECT started_at_ms, latency_ms, ttft_ms, decode_tps, node, model, status_ok,
                    prompt_tokens, completion_tokens, reasoning_tokens, total_tokens
             FROM llm_spans
             WHERE started_at_ms >= ?1
             ORDER BY started_at_ms ASC"
        } else {
            "SELECT started_at_ms, latency_ms, ttft_ms, decode_tps, node, model, status_ok,
                    prompt_tokens, completion_tokens, reasoning_tokens, total_tokens
             FROM llm_spans
             ORDER BY started_at_ms ASC"
        };

        let mut stmt = self.conn.prepare(sql)?;
        let map_row = |r: &Row<'_>| -> rusqlite::Result<AnalyticsRow> {
            Ok(AnalyticsRow {
                started_at_ms: r.get(0)?,
                latency_ms: r.get(1)?,
                ttft_ms: r.get(2)?,
                decode_tps: r.get(3)?,
                node: r.get(4)?,
                model: r.get(5)?,
                status_ok: r.get::<_, i64>(6)? != 0,
                prompt_tokens: r.get::<_, i64>(7)?.max(0) as u64,
                completion_tokens: r.get::<_, i64>(8)?.max(0) as u64,
                reasoning_tokens: r.get::<_, i64>(9)?.max(0) as u64,
                total_tokens: r.get::<_, i64>(10)?.max(0) as u64,
            })
        };
        let rows: Vec<AnalyticsRow> = if let Some(since) = since_ms {
            stmt.query_map(params![since], map_row)?
                .collect::<Result<Vec<_>, _>>()?
        } else {
            stmt.query_map([], map_row)?
                .collect::<Result<Vec<_>, _>>()?
        };

        let total_calls = rows.len();
        let mut error_calls = 0usize;
        let mut prompt_tokens = 0u64;
        let mut completion_tokens = 0u64;
        let mut reasoning_tokens = 0u64;
        let mut total_tokens = 0u64;
        let mut latencies: Vec<f64> = Vec::with_capacity(total_calls);
        let mut ttfts: Vec<f64> = Vec::new();
        let mut tps_sum = 0.0f64;
        let mut tps_count = 0usize;

        #[derive(Default)]
        struct GroupAcc {
            calls: usize,
            error_calls: usize,
            prompt_tokens: u64,
            completion_tokens: u64,
            reasoning_tokens: u64,
            total_tokens: u64,
            latencies: Vec<f64>,
            ttft_sum: f64,
            ttft_count: usize,
            tps_sum: f64,
            tps_count: usize,
        }

        let mut node_groups: BTreeMap<String, GroupAcc> = BTreeMap::new();
        let mut model_groups: BTreeMap<String, GroupAcc> = BTreeMap::new();

        // Adapt bucket size for "all" if all spans fall within <= 24h so charts look crisp.
        let bucket_ms = if normalized_win == "all" && rows.len() >= 2 {
            let span_ms = (rows.last().map(|r| r.started_at_ms).unwrap_or(0)
                - rows.first().map(|r| r.started_at_ms).unwrap_or(0))
            .max(1);
            if span_ms <= 3_600_000 {
                300_000
            } else if span_ms <= 86_400_000 {
                3_600_000
            } else if span_ms <= 7 * 86_400_000 {
                21_600_000
            } else {
                86_400_000
            }
        } else {
            default_bucket_ms
        };

        #[derive(Default)]
        struct BucketAcc {
            calls: usize,
            error_calls: usize,
            prompt_tokens: u64,
            completion_tokens: u64,
            reasoning_tokens: u64,
            tps_sum: f64,
            tps_count: usize,
            lat_sum: f64,
        }
        let mut buckets: BTreeMap<i64, BucketAcc> = BTreeMap::new();

        for r in &rows {
            if !r.status_ok {
                error_calls += 1;
            }
            prompt_tokens = prompt_tokens.saturating_add(r.prompt_tokens);
            completion_tokens = completion_tokens.saturating_add(r.completion_tokens);
            reasoning_tokens = reasoning_tokens.saturating_add(r.reasoning_tokens);
            let row_tot = if r.total_tokens > 0 {
                r.total_tokens
            } else {
                r.prompt_tokens.saturating_add(r.completion_tokens)
            };
            total_tokens = total_tokens.saturating_add(row_tot);

            if r.latency_ms.is_finite() && r.latency_ms >= 0.0 {
                latencies.push(r.latency_ms);
            }
            if let Some(t) = r.ttft_ms
                && t.is_finite()
                && t > 0.0
            {
                ttfts.push(t);
            }
            if let Some(tps) = r.decode_tps
                && tps.is_finite()
                && tps > 0.0
            {
                tps_sum += tps;
                tps_count += 1;
            }

            let update_group = |acc: &mut GroupAcc| {
                acc.calls += 1;
                if !r.status_ok {
                    acc.error_calls += 1;
                }
                acc.prompt_tokens = acc.prompt_tokens.saturating_add(r.prompt_tokens);
                acc.completion_tokens = acc.completion_tokens.saturating_add(r.completion_tokens);
                acc.reasoning_tokens = acc.reasoning_tokens.saturating_add(r.reasoning_tokens);
                acc.total_tokens = acc.total_tokens.saturating_add(row_tot);
                if r.latency_ms.is_finite() && r.latency_ms >= 0.0 {
                    acc.latencies.push(r.latency_ms);
                }
                if let Some(t) = r.ttft_ms
                    && t.is_finite()
                    && t > 0.0
                {
                    acc.ttft_sum += t;
                    acc.ttft_count += 1;
                }
                if let Some(tps) = r.decode_tps
                    && tps.is_finite()
                    && tps > 0.0
                {
                    acc.tps_sum += tps;
                    acc.tps_count += 1;
                }
            };

            let node_key = if r.node.trim().is_empty() {
                "local".to_string()
            } else {
                r.node.clone()
            };
            update_group(node_groups.entry(node_key).or_default());

            let model_key = if r.model.trim().is_empty() {
                "unknown".to_string()
            } else {
                r.model.clone()
            };
            update_group(model_groups.entry(model_key).or_default());

            let b_start = (r.started_at_ms / bucket_ms) * bucket_ms;
            let b = buckets.entry(b_start).or_default();
            b.calls += 1;
            if !r.status_ok {
                b.error_calls += 1;
            }
            b.prompt_tokens = b.prompt_tokens.saturating_add(r.prompt_tokens);
            b.completion_tokens = b.completion_tokens.saturating_add(r.completion_tokens);
            b.reasoning_tokens = b.reasoning_tokens.saturating_add(r.reasoning_tokens);
            if r.latency_ms.is_finite() && r.latency_ms >= 0.0 {
                b.lat_sum += r.latency_ms;
            }
            if let Some(tps) = r.decode_tps
                && tps.is_finite()
                && tps > 0.0
            {
                b.tps_sum += tps;
                b.tps_count += 1;
            }
        }

        latencies.sort_by(|a, b| a.total_cmp(b));
        ttfts.sort_by(|a, b| a.total_cmp(b));

        let finalize_groups = |map: BTreeMap<String, GroupAcc>| -> Vec<TraceBreakdownRow> {
            let mut out: Vec<TraceBreakdownRow> = map
                .into_iter()
                .map(|(key, mut acc)| {
                    acc.latencies.sort_by(|a, b| a.total_cmp(b));
                    let avg_lat = if acc.latencies.is_empty() {
                        0.0
                    } else {
                        acc.latencies.iter().sum::<f64>() / acc.latencies.len() as f64
                    };
                    TraceBreakdownRow {
                        key,
                        calls: acc.calls,
                        error_calls: acc.error_calls,
                        error_rate_pct: if acc.calls > 0 {
                            (acc.error_calls as f64 / acc.calls as f64) * 100.0
                        } else {
                            0.0
                        },
                        prompt_tokens: acc.prompt_tokens,
                        completion_tokens: acc.completion_tokens,
                        reasoning_tokens: acc.reasoning_tokens,
                        total_tokens: acc.total_tokens,
                        avg_latency_ms: avg_lat,
                        p50_latency_ms: percentile_sorted(&acc.latencies, 0.50),
                        avg_ttft_ms: if acc.ttft_count > 0 {
                            acc.ttft_sum / acc.ttft_count as f64
                        } else {
                            0.0
                        },
                        avg_decode_tps: if acc.tps_count > 0 {
                            acc.tps_sum / acc.tps_count as f64
                        } else {
                            0.0
                        },
                    }
                })
                .collect();
            out.sort_by(|a, b| b.calls.cmp(&a.calls).then_with(|| a.key.cmp(&b.key)));
            out
        };

        let series = buckets
            .into_iter()
            .map(|(bucket_start_ms, b)| TraceTimeBucket {
                bucket_start_ms,
                calls: b.calls,
                error_calls: b.error_calls,
                prompt_tokens: b.prompt_tokens,
                completion_tokens: b.completion_tokens,
                reasoning_tokens: b.reasoning_tokens,
                avg_decode_tps: if b.tps_count > 0 {
                    b.tps_sum / b.tps_count as f64
                } else {
                    0.0
                },
                avg_latency_ms: if b.calls > 0 {
                    b.lat_sum / b.calls as f64
                } else {
                    0.0
                },
            })
            .collect();

        let cloud_savings = default_cloud_price_tiers()
            .into_iter()
            .map(|tier| CloudSavingsEstimate {
                estimated_usd: estimate_cloud_cost_usd(
                    prompt_tokens,
                    completion_tokens,
                    tier.input_per_1m_usd,
                    tier.output_per_1m_usd,
                ),
                tier_id: tier.id,
                label: tier.label,
                input_per_1m_usd: tier.input_per_1m_usd,
                output_per_1m_usd: tier.output_per_1m_usd,
            })
            .collect();

        Ok(TraceAnalyticsResponse {
            window: normalized_win.to_string(),
            total_calls,
            error_calls,
            error_rate_pct: if total_calls > 0 {
                (error_calls as f64 / total_calls as f64) * 100.0
            } else {
                0.0
            },
            prompt_tokens,
            completion_tokens,
            reasoning_tokens,
            total_tokens,
            p50_latency_ms: percentile_sorted(&latencies, 0.50),
            p95_latency_ms: percentile_sorted(&latencies, 0.95),
            p50_ttft_ms: percentile_sorted(&ttfts, 0.50),
            avg_decode_tps: if tps_count > 0 {
                tps_sum / tps_count as f64
            } else {
                0.0
            },
            by_node: finalize_groups(node_groups),
            by_model: finalize_groups(model_groups),
            series,
            cloud_savings,
        })
    }

    pub fn export_traces(&self, filter: &TraceFilter, format: &str) -> CoreResult<String> {
        let limit = filter.limit.unwrap_or(5000).clamp(1, 50_000);
        let (where_sql, mut params) = build_where_clause(filter);
        params.push(SqlValue::Integer(limit as i64));

        let sql = format!(
            "SELECT {SELECT_SPAN_COLUMNS} FROM llm_spans s {where_sql}
             ORDER BY s.started_at_ms DESC, s.span_id DESC
             LIMIT ?"
        );
        let mut stmt = self.conn.prepare(&sql)?;
        let spans = stmt
            .query_map(params_from_iter(params.iter()), row_to_span_record)?
            .collect::<Result<Vec<_>, _>>()?;

        if format.trim().eq_ignore_ascii_case("csv") {
            let mut out = String::from(
                "timestamp,trace_id,span_id,parent_span_id,project,node,provider,model,status_ok,status_code,latency_ms,ttft_ms,decode_tps,prompt_tokens,completion_tokens,reasoning_tokens,total_tokens,source,error_message\n",
            );
            for s in spans {
                let fields = [
                    format_ts_iso(s.started_at_ms),
                    s.trace_id,
                    s.span_id,
                    s.parent_span_id.unwrap_or_default(),
                    s.project_name,
                    s.node,
                    s.provider,
                    s.model,
                    s.status_ok.to_string(),
                    s.status_code.map(|c| c.to_string()).unwrap_or_default(),
                    format!("{:.2}", s.latency_ms),
                    s.ttft_ms.map(|v| format!("{v:.2}")).unwrap_or_default(),
                    s.decode_tps.map(|v| format!("{v:.2}")).unwrap_or_default(),
                    s.prompt_tokens.to_string(),
                    s.completion_tokens.to_string(),
                    s.reasoning_tokens.to_string(),
                    s.total_tokens.to_string(),
                    s.source,
                    s.error_message.unwrap_or_default(),
                ];
                let line = fields
                    .iter()
                    .map(|f| csv_escape(f))
                    .collect::<Vec<_>>()
                    .join(",");
                out.push_str(&line);
                out.push('\n');
            }
            Ok(out)
        } else {
            let mut out = String::new();
            for s in spans {
                if let Ok(line) = serde_json::to_string(&s) {
                    out.push_str(&line);
                    out.push('\n');
                }
            }
            Ok(out)
        }
    }

    pub fn prune_llm_spans(
        &mut self,
        now_ms: i64,
        retention_days: u32,
        max_rows: usize,
    ) -> CoreResult<usize> {
        let tx = self.conn.transaction()?;
        let mut to_delete: HashSet<String> = HashSet::new();

        if retention_days > 0 {
            let cutoff = now_ms.saturating_sub(i64::from(retention_days) * 86_400_000);
            let mut stmt = tx.prepare("SELECT span_id FROM llm_spans WHERE started_at_ms < ?1")?;
            for id in stmt
                .query_map(params![cutoff], |r| r.get::<_, String>(0))?
                .collect::<Result<Vec<_>, _>>()?
            {
                to_delete.insert(id);
            }
        }

        if max_rows > 0 {
            let mut stmt = tx.prepare(
                "SELECT span_id FROM llm_spans
                 ORDER BY started_at_ms DESC, span_id DESC
                 LIMIT -1 OFFSET ?1",
            )?;
            for id in stmt
                .query_map(params![max_rows as i64], |r| r.get::<_, String>(0))?
                .collect::<Result<Vec<_>, _>>()?
            {
                to_delete.insert(id);
            }
        }

        let deleted = to_delete.len();
        if !to_delete.is_empty() {
            let mut del_span = tx.prepare("DELETE FROM llm_spans WHERE span_id = ?1")?;
            let mut del_fts = tx.prepare("DELETE FROM llm_spans_fts WHERE span_id = ?1")?;
            for id in &to_delete {
                del_span.execute(params![id])?;
                del_fts.execute(params![id])?;
            }
        }
        tx.commit()?;
        Ok(deleted)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::TelemetrySample;

    fn sample_span(
        span_id: &str,
        trace_id: &str,
        parent: Option<&str>,
        started_at_ms: i64,
        node: &str,
        model: &str,
        status_ok: bool,
    ) -> LlmSpanRecord {
        LlmSpanRecord {
            span_id: span_id.to_string(),
            trace_id: trace_id.to_string(),
            parent_span_id: parent.map(str::to_string),
            span_name: "ChatCompletion".to_string(),
            span_kind: "LLM".to_string(),
            project_name: "murmur".to_string(),
            started_at_ms,
            ended_at_ms: started_at_ms + 1200,
            latency_ms: 1200.0,
            ttft_ms: Some(140.0),
            decode_tps: Some(48.5),
            node: node.to_string(),
            provider: if node == "local" {
                "unsloth".to_string()
            } else {
                format!("remote:{node}")
            },
            model: model.to_string(),
            asked_model: model.to_string(),
            status_code: Some(if status_ok { 200 } else { 503 }),
            status_ok,
            error_message: if status_ok {
                None
            } else {
                Some("ephemeral node disconnected".to_string())
            },
            prompt_tokens: 1_000,
            completion_tokens: 500,
            reasoning_tokens: 120,
            total_tokens: 1_500,
            input_messages_json: r#"[{"role":"user","content":"Fix the quantum flux capacitor"}]"#
                .to_string(),
            output_content: "Patched the flux regulator cleanly.".to_string(),
            reasoning_content: "Inspecting regulator loop bounds first.".to_string(),
            tool_calls_json: "[]".to_string(),
            attributes_json: r#"{"temperature":0.2}"#.to_string(),
            source: "proxy".to_string(),
        }
    }

    #[test]
    fn llm_spans_insert_fts5_search_detail_hardware_analytics_and_prune() {
        let mut store = TelemetryStore::open_in_memory().unwrap();
        let t0 = 1_766_600_000_000i64;

        // Insert hardware telemetry samples around t0.
        let hw = TelemetrySample {
            ts: t0 as f64 / 1000.0,
            gpu_temp: 68.5,
            power_w: 84.0,
            gpu_busy: 79.0,
            vram_used_gb: 6.2,
            gtt_used_gb: 14.8,
            total_mem_gb: 64.0,
            load_1m: 2.4,
            decode_tps: 48.5,
            ..Default::default()
        };
        store.insert_sample(&hw).unwrap();

        let s1 = sample_span("sp1", "tr1", None, t0, "local", "model-a", true);
        let mut s2 = sample_span("sp2", "tr1", Some("sp1"), t0 + 300, "colab", "model-b", true);
        s2.output_content = "Verified Rust borrow checker invariants.".to_string();
        s2.latency_ms = 2400.0;
        s2.ttft_ms = Some(280.0);
        s2.decode_tps = Some(35.0);
        let s3 = sample_span(
            "sp3",
            "tr2",
            None,
            t0 - 40 * 86_400_000,
            "colab",
            "model-b",
            false,
        );
        store.insert_llm_spans_batch(&[s1, s2, s3]).unwrap();
        assert_eq!(store.llm_span_count().unwrap(), 3);

        // FTS5 search matches output, reasoning, prompt, and error cleanly.
        let fts_res = store
            .query_traces(&TraceFilter {
                q: Some("borrow checker".to_string()),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(fts_res.total, 1);
        assert_eq!(fts_res.spans[0].span_id, "sp2");

        // Error + node filters compose cleanly.
        let err_res = store
            .query_traces(&TraceFilter {
                node: Some("colab".to_string()),
                status: Some("err".to_string()),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(err_res.total, 1);
        assert_eq!(err_res.spans[0].span_id, "sp3");

        // Trace detail returns tree + correlated hardware metrics.
        let detail = store.get_trace_detail("tr1").unwrap().expect("trace tr1");
        assert_eq!(detail.spans.len(), 2);
        assert_eq!(detail.spans[0].span_id, "sp1");
        assert_eq!(detail.spans[1].parent_span_id.as_deref(), Some("sp1"));
        let hw_ctx = detail.hardware.expect("hardware context correlated");
        assert_eq!(hw_ctx.sample_count, 1);
        assert!((hw_ctx.avg_gpu_temp_c - 68.5).abs() < 0.01);
        assert!((hw_ctx.avg_power_w - 84.0).abs() < 0.01);

        // Analytics aggregates tokens, percentiles, breakdowns, and cloud spend savings.
        let analytics = store.query_trace_analytics("all", t0 + 10_000).unwrap();
        assert_eq!(analytics.total_calls, 3);
        assert_eq!(analytics.error_calls, 1);
        assert_eq!(analytics.prompt_tokens, 3_000);
        assert_eq!(analytics.completion_tokens, 1_500);
        assert_eq!(analytics.reasoning_tokens, 360);
        assert_eq!(analytics.by_node.len(), 2);
        assert_eq!(analytics.by_model.len(), 2);
        let sonnet = analytics
            .cloud_savings
            .iter()
            .find(|c| c.tier_id == "sonnet")
            .expect("sonnet tier");
        let expected_sonnet = (3_000.0 / 1e6) * 3.0 + (1_500.0 / 1e6) * 15.0;
        assert!((sonnet.estimated_usd - expected_sonnet).abs() < 1e-9);

        // Export JSONL & CSV both work cleanly.
        let csv = store.export_traces(&TraceFilter::default(), "csv").unwrap();
        assert!(csv.starts_with("timestamp,trace_id,span_id"));
        assert!(csv.contains("ephemeral node disconnected"));
        let jsonl = store
            .export_traces(&TraceFilter::default(), "jsonl")
            .unwrap();
        assert_eq!(jsonl.lines().count(), 3);

        // Prune removes >30-day old span s3 and keeps FTS5 in sync.
        let deleted = store.prune_llm_spans(t0 + 10_000, 30, 50_000).unwrap();
        assert_eq!(deleted, 1);
        assert_eq!(store.llm_span_count().unwrap(), 2);
        let after_fts = store
            .query_traces(&TraceFilter {
                q: Some("disconnected".to_string()),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(after_fts.total, 0);

        // Max-rows cap prunes oldest remaining row cleanly.
        let deleted_cap = store.prune_llm_spans(t0 + 10_000, 365, 1).unwrap();
        assert_eq!(deleted_cap, 1);
        assert_eq!(store.llm_span_count().unwrap(), 1);
    }
}
