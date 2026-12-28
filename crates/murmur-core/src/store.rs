use std::collections::BTreeMap;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::Path;
use std::str::FromStr;

#[cfg(not(target_arch = "wasm32"))]
use rusqlite::types::Value;
#[cfg(not(target_arch = "wasm32"))]
use rusqlite::{Connection, OptionalExtension, Row, params, params_from_iter};
use serde::{Deserialize, Serialize};

use crate::error::{CoreError, CoreResult};

pub const METRIC_COLUMNS: &[&str] = &[
    // Memory & UMA Residency (11)
    "total_mem_gb",
    "ai_mem_gb",
    "strata_mem_gb",
    "ollama_mem_gb",
    "system_mem_gb",
    "free_mem_gb",
    "gtt_used_gb",
    "vram_used_gb",
    "cached_gb",
    "swap_used_gb",
    "zfs_arc_gb",
    // Token Velocity & Inference Efficiency (7)
    "decode_tps",
    "prefill_tps",
    "strata_decode_tps",
    "ollama_decode_tps",
    "ms_per_tok",
    "mtp_accept_pct",
    "energy_tok_per_w",
    // GPU, Clocks, Power & Rails (6)
    "gpu_busy",
    "sclk_mhz",
    "power_w",
    "vddgfx_mv",
    "vddnb_mv",
    "gpu_temp",
    // CPU, Board Thermals & Cooling (8)
    "cpu_busy",
    "cpu_freq_mhz",
    "load_1m",
    "cpu_temp",
    "ram_temp",
    "nvme_temp",
    "ambient_temp",
    "fan_rpm",
    // Storage & Network Throughput (4)
    "disk_read_mb_s",
    "disk_write_mb_s",
    "net_rx_mb_s",
    "net_tx_mb_s",
    // Unsloth Studio & Local Model Repository (3)
    "unsloth_online",
    "unsloth_latency_ms",
    "local_gguf_count",
];

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct TelemetrySample {
    pub ts: f64,
    // Memory & UMA Residency
    pub total_mem_gb: f64,
    pub ai_mem_gb: f64,
    pub strata_mem_gb: f64,
    pub ollama_mem_gb: f64,
    pub system_mem_gb: f64,
    pub free_mem_gb: f64,
    pub gtt_used_gb: f64,
    pub vram_used_gb: f64,
    pub cached_gb: f64,
    pub swap_used_gb: f64,
    pub zfs_arc_gb: f64,
    // Token Velocity & Inference Efficiency
    pub decode_tps: f64,
    pub prefill_tps: f64,
    pub strata_decode_tps: f64,
    pub ollama_decode_tps: f64,
    pub ms_per_tok: f64,
    pub mtp_accept_pct: f64,
    pub energy_tok_per_w: f64,
    // GPU, Clocks, Power & Rails
    pub gpu_busy: f64,
    pub sclk_mhz: f64,
    pub power_w: f64,
    pub vddgfx_mv: f64,
    pub vddnb_mv: f64,
    pub gpu_temp: f64,
    // CPU, Board Thermals & Cooling
    pub cpu_busy: f64,
    pub cpu_freq_mhz: f64,
    pub load_1m: f64,
    pub cpu_temp: f64,
    pub ram_temp: f64,
    pub nvme_temp: f64,
    pub ambient_temp: f64,
    pub fan_rpm: f64,
    // Storage & Network Throughput
    pub disk_read_mb_s: f64,
    pub disk_write_mb_s: f64,
    pub net_rx_mb_s: f64,
    pub net_tx_mb_s: f64,
    // Unsloth Studio & Local Model Repository
    pub unsloth_online: f64,
    pub unsloth_latency_ms: f64,
    pub local_gguf_count: f64,
}

impl TelemetrySample {
    fn to_values(&self) -> [f64; 39] {
        [
            self.total_mem_gb,
            self.ai_mem_gb,
            self.strata_mem_gb,
            self.ollama_mem_gb,
            self.system_mem_gb,
            self.free_mem_gb,
            self.gtt_used_gb,
            self.vram_used_gb,
            self.cached_gb,
            self.swap_used_gb,
            self.zfs_arc_gb,
            self.decode_tps,
            self.prefill_tps,
            self.strata_decode_tps,
            self.ollama_decode_tps,
            self.ms_per_tok,
            self.mtp_accept_pct,
            self.energy_tok_per_w,
            self.gpu_busy,
            self.sclk_mhz,
            self.power_w,
            self.vddgfx_mv,
            self.vddnb_mv,
            self.gpu_temp,
            self.cpu_busy,
            self.cpu_freq_mhz,
            self.load_1m,
            self.cpu_temp,
            self.ram_temp,
            self.nvme_temp,
            self.ambient_temp,
            self.fan_rpm,
            self.disk_read_mb_s,
            self.disk_write_mb_s,
            self.net_rx_mb_s,
            self.net_tx_mb_s,
            self.unsloth_online,
            self.unsloth_latency_ms,
            self.local_gguf_count,
        ]
    }

    fn from_slice(ts: f64, v: &[f64]) -> Self {
        Self {
            ts,
            total_mem_gb: v[0],
            ai_mem_gb: v[1],
            strata_mem_gb: v[2],
            ollama_mem_gb: v[3],
            system_mem_gb: v[4],
            free_mem_gb: v[5],
            gtt_used_gb: v[6],
            vram_used_gb: v[7],
            cached_gb: v[8],
            swap_used_gb: v[9],
            zfs_arc_gb: v[10],
            decode_tps: v[11],
            prefill_tps: v[12],
            strata_decode_tps: v[13],
            ollama_decode_tps: v[14],
            ms_per_tok: v[15],
            mtp_accept_pct: v[16],
            energy_tok_per_w: v[17],
            gpu_busy: v[18],
            sclk_mhz: v[19],
            power_w: v[20],
            vddgfx_mv: v[21],
            vddnb_mv: v[22],
            gpu_temp: v[23],
            cpu_busy: v[24],
            cpu_freq_mhz: v[25],
            load_1m: v[26],
            cpu_temp: v[27],
            ram_temp: v[28],
            nvme_temp: v[29],
            ambient_temp: v[30],
            fan_rpm: v[31],
            disk_read_mb_s: v[32],
            disk_write_mb_s: v[33],
            net_rx_mb_s: v[34],
            net_tx_mb_s: v[35],
            unsloth_online: v[36],
            unsloth_latency_ms: v[37],
            local_gguf_count: v[38],
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HistoryWindow {
    OneMin,
    FiveMin,
    FifteenMin,
    OneHour,
    SixHours,
    TwentyFourHours,
    Custom { start_ts: f64, end_ts: f64 },
}

impl HistoryWindow {
    pub fn bounds(self, now_ts: f64) -> (f64, f64) {
        match self {
            Self::OneMin => (now_ts - 60.0, now_ts),
            Self::FiveMin => (now_ts - 300.0, now_ts),
            Self::FifteenMin => (now_ts - 900.0, now_ts),
            Self::OneHour => (now_ts - 3_600.0, now_ts),
            Self::SixHours => (now_ts - 21_600.0, now_ts),
            Self::TwentyFourHours => (now_ts - 86_400.0, now_ts),
            Self::Custom { start_ts, end_ts } => {
                if end_ts >= start_ts {
                    (start_ts, end_ts)
                } else {
                    (end_ts, start_ts)
                }
            }
        }
    }
}

impl FromStr for HistoryWindow {
    type Err = CoreError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "1m" | "minute" | "60s" => Ok(Self::OneMin),
            "5m" | "5min" => Ok(Self::FiveMin),
            "15m" | "15min" => Ok(Self::FifteenMin),
            "1h" | "hour" | "60m" => Ok(Self::OneHour),
            "6h" | "6hr" => Ok(Self::SixHours),
            "24h" | "day" | "1d" => Ok(Self::TwentyFourHours),
            other => Err(CoreError::InvalidWindow(format!(
                "unsupported window '{other}' (expected: 1m, 5m, 15m, 1h, 6h, 24h)"
            ))),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HistoryBucket {
    pub ts: f64,
    pub sample_count: u64,
    pub avg: TelemetrySample,
    pub max: TelemetrySample,
    pub min: TelemetrySample,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BenchmarkRecord {
    pub engine: String,
    pub model_id: String,
    #[serde(default)]
    pub display_name: String,
    #[serde(default)]
    pub quant: String,
    #[serde(default)]
    pub size_gb: f64,
    #[serde(default)]
    pub context_tested: u32,
    #[serde(default)]
    pub total_tokens: u32,
    #[serde(default)]
    pub decode_tok_s: f64,
    #[serde(default)]
    pub prefill_tok_s: f64,
    #[serde(default)]
    pub ttft_ms: f64,
    #[serde(default)]
    pub elapsed_s: f64,
    #[serde(default)]
    pub draft_accept_pct: f64,
    #[serde(default)]
    pub peak_mem_gb: f64,
    #[serde(default)]
    pub avg_power_w: f64,
    #[serde(default)]
    pub tok_per_w: f64,
    #[serde(default)]
    pub joules_per_tok: f64,
    #[serde(default)]
    pub status: String,
    #[serde(default)]
    pub error: String,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub last_tested: String,
}

impl BenchmarkRecord {
    pub fn key(&self) -> String {
        format!("{}:{}", self.engine, self.model_id)
    }
}

#[cfg(not(target_arch = "wasm32"))]
pub struct TelemetryStore {
    pub(crate) conn: Connection,
    insert_raw_sql: String,
}

#[cfg(not(target_arch = "wasm32"))]
impl TelemetryStore {
    pub fn open(path: &Path) -> CoreResult<Self> {
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            fs::create_dir_all(parent)?;
        }
        let conn = Connection::open(path)?;
        conn.pragma_update(None, "journal_mode", "WAL")?;
        Self::from_connection(conn)
    }

    pub fn open_in_memory() -> CoreResult<Self> {
        let conn = Connection::open_in_memory()?;
        Self::from_connection(conn)
    }

    fn from_connection(conn: Connection) -> CoreResult<Self> {
        conn.execute_batch(
            "PRAGMA synchronous=NORMAL;
             PRAGMA temp_store=MEMORY;
             PRAGMA cache_size=-8000;
             PRAGMA busy_timeout=5000;",
        )?;

        let raw_cols_ddl = METRIC_COLUMNS
            .iter()
            .map(|c| format!("{c} REAL NOT NULL DEFAULT 0.0"))
            .collect::<Vec<_>>()
            .join(",\n");

        conn.execute_batch(&format!(
            "CREATE TABLE IF NOT EXISTS samples_raw (
                ts REAL PRIMARY KEY,
                {raw_cols_ddl}
            );
            CREATE INDEX IF NOT EXISTS idx_samples_raw_ts ON samples_raw(ts);"
        ))?;

        let rollup_cols_ddl = METRIC_COLUMNS
            .iter()
            .map(|c| {
                format!(
                    "avg_{c} REAL NOT NULL DEFAULT 0.0, max_{c} REAL NOT NULL DEFAULT 0.0, min_{c} REAL NOT NULL DEFAULT 0.0"
                )
            })
            .collect::<Vec<_>>()
            .join(",\n");

        conn.execute_batch(&format!(
            "CREATE TABLE IF NOT EXISTS samples_rollup_1m (
                bucket_ts INTEGER PRIMARY KEY,
                sample_count INTEGER NOT NULL DEFAULT 1,
                {rollup_cols_ddl}
            );
            CREATE INDEX IF NOT EXISTS idx_samples_rollup_1m_ts ON samples_rollup_1m(bucket_ts);"
        ))?;

        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS benchmarks (
                key TEXT PRIMARY KEY,
                engine TEXT NOT NULL,
                model_id TEXT NOT NULL,
                payload_json TEXT NOT NULL,
                last_tested TEXT NOT NULL DEFAULT ''
            );
            CREATE TABLE IF NOT EXISTS orch_policies (
                scope_key TEXT PRIMARY KEY,
                mode TEXT NOT NULL,
                silent INTEGER NOT NULL,
                routing_scope TEXT NOT NULL,
                stop_gate INTEGER NOT NULL,
                gate_cmd TEXT NOT NULL,
                updated_at_ms INTEGER NOT NULL
            );
            CREATE TABLE IF NOT EXISTS orch_profiles (
                model_key TEXT PRIMARY KEY,
                aliases_json TEXT NOT NULL,
                scores_json TEXT NOT NULL,
                prefer_no_think INTEGER NOT NULL,
                notes TEXT NOT NULL,
                source TEXT NOT NULL,
                updated_at_ms INTEGER NOT NULL
            );
            CREATE TABLE IF NOT EXISTS orch_coding_evals (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                ts TEXT NOT NULL,
                node TEXT NOT NULL,
                model_id TEXT NOT NULL,
                backend TEXT NOT NULL,
                task_type TEXT NOT NULL,
                no_think INTEGER NOT NULL,
                attempts INTEGER NOT NULL,
                attempt_1_pass INTEGER NOT NULL,
                final_pass INTEGER NOT NULL,
                elapsed_s REAL NOT NULL,
                prompt_tokens INTEGER NOT NULL,
                completion_tokens INTEGER NOT NULL,
                effective_tok_s REAL NOT NULL,
                verify_cmd TEXT NOT NULL
            );
            CREATE INDEX IF NOT EXISTS idx_orch_coding_evals_model_task
                ON orch_coding_evals(model_id, task_type);
            CREATE TABLE IF NOT EXISTS scheduled_tasks (
                id TEXT PRIMARY KEY,
                payload_json TEXT NOT NULL,
                updated_at_ms INTEGER NOT NULL
            );",
        )?;
        crate::traces::init_trace_schema(&conn)?;

        Self::ensure_columns(&conn, "samples_raw", METRIC_COLUMNS)?;
        let rollup_needed: Vec<String> = METRIC_COLUMNS
            .iter()
            .flat_map(|c| [format!("avg_{c}"), format!("max_{c}"), format!("min_{c}")])
            .collect();
        let rollup_refs: Vec<&str> = rollup_needed.iter().map(String::as_str).collect();
        Self::ensure_columns(&conn, "samples_rollup_1m", &rollup_refs)?;

        let col_names = std::iter::once("ts")
            .chain(METRIC_COLUMNS.iter().copied())
            .collect::<Vec<_>>()
            .join(", ");
        let placeholders = (0..=METRIC_COLUMNS.len())
            .map(|_| "?")
            .collect::<Vec<_>>()
            .join(", ");
        let insert_raw_sql =
            format!("INSERT OR REPLACE INTO samples_raw ({col_names}) VALUES ({placeholders})");

        Ok(Self {
            conn,
            insert_raw_sql,
        })
    }

    fn ensure_columns(conn: &Connection, table: &str, expected: &[&str]) -> CoreResult<()> {
        let mut stmt = conn.prepare(&format!("PRAGMA table_info({table})"))?;
        let existing: std::collections::HashSet<String> = stmt
            .query_map([], |row| row.get::<_, String>(1))?
            .collect::<Result<_, _>>()?;
        for col in expected {
            if !existing.contains(*col) {
                conn.execute(
                    &format!("ALTER TABLE {table} ADD COLUMN {col} REAL NOT NULL DEFAULT 0.0"),
                    [],
                )?;
            }
        }
        Ok(())
    }

    pub fn journal_mode(&self) -> CoreResult<String> {
        let mode: String = self
            .conn
            .query_row("PRAGMA journal_mode", [], |r| r.get(0))?;
        Ok(mode)
    }

    pub fn quick_check(&self) -> CoreResult<bool> {
        let res: String = self
            .conn
            .query_row("PRAGMA quick_check", [], |r| r.get(0))?;
        Ok(res.eq_ignore_ascii_case("ok"))
    }

    fn sample_params(sample: &TelemetrySample) -> Vec<Value> {
        let mut vals = Vec::with_capacity(1 + METRIC_COLUMNS.len());
        vals.push(Value::Real(sample.ts));
        for v in sample.to_values() {
            vals.push(Value::Real(v));
        }
        vals
    }

    pub fn insert_sample(&mut self, sample: &TelemetrySample) -> CoreResult<()> {
        let vals = Self::sample_params(sample);
        self.conn
            .execute(&self.insert_raw_sql, params_from_iter(vals))?;
        Ok(())
    }

    pub fn insert_samples_batch(&mut self, samples: &[TelemetrySample]) -> CoreResult<usize> {
        let tx = self.conn.transaction()?;
        {
            let mut stmt = tx.prepare(&self.insert_raw_sql)?;
            for sample in samples {
                let vals = Self::sample_params(sample);
                stmt.execute(params_from_iter(vals))?;
            }
        }
        tx.commit()?;
        Ok(samples.len())
    }

    pub fn rollup_completed_minutes(&mut self, now_ts: f64) -> CoreResult<usize> {
        let cutoff_ts = (now_ts / 60.0).floor() * 60.0;
        let target_cols = std::iter::once("bucket_ts".to_string())
            .chain(std::iter::once("sample_count".to_string()))
            .chain(
                METRIC_COLUMNS
                    .iter()
                    .flat_map(|c| [format!("avg_{c}"), format!("max_{c}"), format!("min_{c}")]),
            )
            .collect::<Vec<_>>()
            .join(", ");

        let select_exprs = METRIC_COLUMNS
            .iter()
            .flat_map(|c| [format!("AVG({c})"), format!("MAX({c})"), format!("MIN({c})")])
            .collect::<Vec<_>>()
            .join(", ");

        let sql = format!(
            "INSERT OR REPLACE INTO samples_rollup_1m ({target_cols})
             SELECT CAST(ts / 60 AS INTEGER) * 60 AS bucket_ts, COUNT(*), {select_exprs}
             FROM samples_raw
             WHERE ts < ?1
             GROUP BY bucket_ts
             ORDER BY bucket_ts ASC"
        );
        let changed = self.conn.execute(&sql, params![cutoff_ts])?;
        Ok(changed)
    }

    pub fn prune_retention(
        &mut self,
        now_ts: f64,
        raw_retention_secs: u64,
        rollup_retention_secs: u64,
    ) -> CoreResult<(usize, usize)> {
        let raw_cutoff = now_ts - raw_retention_secs as f64;
        let rollup_cutoff = (now_ts - rollup_retention_secs as f64) as i64;
        let raw_deleted = self
            .conn
            .execute("DELETE FROM samples_raw WHERE ts < ?1", params![raw_cutoff])?;
        let rollup_deleted = self.conn.execute(
            "DELETE FROM samples_rollup_1m WHERE bucket_ts < ?1",
            params![rollup_cutoff],
        )?;
        Ok((raw_deleted, rollup_deleted))
    }

    pub fn raw_sample_count(&self) -> CoreResult<u64> {
        let count: i64 = self
            .conn
            .query_row("SELECT COUNT(*) FROM samples_raw", [], |r| r.get(0))?;
        Ok(count.max(0) as u64)
    }

    pub fn rollup_bucket_count(&self) -> CoreResult<u64> {
        let count: i64 = self
            .conn
            .query_row("SELECT COUNT(*) FROM samples_rollup_1m", [], |r| r.get(0))?;
        Ok(count.max(0) as u64)
    }

    pub fn query_window(
        &self,
        window: HistoryWindow,
        now_ts: f64,
        max_points: usize,
    ) -> CoreResult<Vec<HistoryBucket>> {
        let (start_ts, end_ts) = window.bounds(now_ts);
        let span = (end_ts - start_ts).max(1.0);
        let points = max_points.max(1) as f64;
        let bucket_size = (span / points).max(1.0);

        let prefer_rollup = span > 21_600.0;
        if prefer_rollup {
            let rollup_count: i64 = self.conn.query_row(
                "SELECT COUNT(*) FROM samples_rollup_1m WHERE bucket_ts >= ?1 AND bucket_ts <= ?2",
                params![start_ts as i64, end_ts as i64],
                |r| r.get(0),
            )?;
            if rollup_count > 0 {
                return self.query_rollup_buckets(start_ts, end_ts, bucket_size);
            }
        }
        self.query_raw_buckets(start_ts, end_ts, bucket_size)
    }

    fn decode_bucket_row(row: &Row<'_>) -> rusqlite::Result<HistoryBucket> {
        let ts: f64 = row.get(1)?;
        let count_i: i64 = row.get(2)?;
        let n = METRIC_COLUMNS.len();
        let mut avg_v = vec![0.0; n];
        let mut max_v = vec![0.0; n];
        let mut min_v = vec![0.0; n];
        for i in 0..n {
            let base = 3 + i * 3;
            avg_v[i] = row.get(base)?;
            max_v[i] = row.get(base + 1)?;
            min_v[i] = row.get(base + 2)?;
        }
        Ok(HistoryBucket {
            ts,
            sample_count: count_i.max(0) as u64,
            avg: TelemetrySample::from_slice(ts, &avg_v),
            max: TelemetrySample::from_slice(ts, &max_v),
            min: TelemetrySample::from_slice(ts, &min_v),
        })
    }

    fn query_raw_buckets(
        &self,
        start_ts: f64,
        end_ts: f64,
        bucket_size: f64,
    ) -> CoreResult<Vec<HistoryBucket>> {
        let aggs = METRIC_COLUMNS
            .iter()
            .flat_map(|c| [format!("AVG({c})"), format!("MAX({c})"), format!("MIN({c})")])
            .collect::<Vec<_>>()
            .join(", ");
        let sql = format!(
            "SELECT CAST((ts - ?1) / ?3 AS INTEGER) AS b_idx,
                    AVG(ts),
                    COUNT(*),
                    {aggs}
             FROM samples_raw
             WHERE ts >= ?1 AND ts <= ?2
             GROUP BY b_idx
             ORDER BY b_idx ASC"
        );
        let mut stmt = self.conn.prepare(&sql)?;
        let rows = stmt.query_map(
            params![start_ts, end_ts, bucket_size],
            Self::decode_bucket_row,
        )?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r?);
        }
        Ok(out)
    }

    fn query_rollup_buckets(
        &self,
        start_ts: f64,
        end_ts: f64,
        bucket_size: f64,
    ) -> CoreResult<Vec<HistoryBucket>> {
        let aggs = METRIC_COLUMNS
            .iter()
            .flat_map(|c| {
                [
                    format!("AVG(avg_{c})"),
                    format!("MAX(max_{c})"),
                    format!("MIN(min_{c})"),
                ]
            })
            .collect::<Vec<_>>()
            .join(", ");
        let sql = format!(
            "SELECT CAST((bucket_ts - ?1) / ?3 AS INTEGER) AS b_idx,
                    AVG(bucket_ts),
                    SUM(sample_count),
                    {aggs}
             FROM samples_rollup_1m
             WHERE bucket_ts >= ?1 AND bucket_ts <= ?2
             GROUP BY b_idx
             ORDER BY b_idx ASC"
        );
        let mut stmt = self.conn.prepare(&sql)?;
        let rows = stmt.query_map(
            params![start_ts as i64, end_ts as i64, bucket_size],
            Self::decode_bucket_row,
        )?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r?);
        }
        Ok(out)
    }

    pub fn upsert_benchmark(&mut self, rec: &BenchmarkRecord) -> CoreResult<()> {
        let key = rec.key();
        let json = serde_json::to_string(rec)?;
        self.conn.execute(
            "INSERT OR REPLACE INTO benchmarks (key, engine, model_id, payload_json, last_tested)
             VALUES (?1, ?2, ?3, ?4, ?5)",
            params![key, rec.engine, rec.model_id, json, rec.last_tested],
        )?;
        Ok(())
    }

    pub fn get_benchmark(&self, key: &str) -> CoreResult<Option<BenchmarkRecord>> {
        let payload: Option<String> = self
            .conn
            .query_row(
                "SELECT payload_json FROM benchmarks WHERE key = ?1",
                params![key],
                |r| r.get(0),
            )
            .optional()?;
        match payload {
            Some(s) => Ok(Some(serde_json::from_str(&s)?)),
            None => Ok(None),
        }
    }

    pub fn list_benchmarks(&self) -> CoreResult<Vec<BenchmarkRecord>> {
        let mut stmt = self
            .conn
            .prepare("SELECT payload_json FROM benchmarks ORDER BY key ASC")?;
        let rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
        let mut out = Vec::new();
        for row in rows {
            out.push(serde_json::from_str(&row?)?);
        }
        Ok(out)
    }

    pub fn import_benchmarks_json(&mut self, path: &Path) -> CoreResult<usize> {
        let raw = fs::read_to_string(path)?;
        let map: BTreeMap<String, BenchmarkRecord> = serde_json::from_str(&raw)?;
        let tx = self.conn.transaction()?;
        let mut count = 0usize;
        {
            let mut stmt = tx.prepare(
                "INSERT OR REPLACE INTO benchmarks (key, engine, model_id, payload_json, last_tested)
                 VALUES (?1, ?2, ?3, ?4, ?5)",
            )?;
            for (key, rec) in map {
                let json = serde_json::to_string(&rec)?;
                stmt.execute(params![key, rec.engine, rec.model_id, json, rec.last_tested])?;
                count += 1;
            }
        }
        tx.commit()?;
        Ok(count)
    }

    pub fn export_benchmarks_json(&self, path: &Path) -> CoreResult<usize> {
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            fs::create_dir_all(parent)?;
        }
        let mut map: BTreeMap<String, BenchmarkRecord> = BTreeMap::new();
        for rec in self.list_benchmarks()? {
            map.insert(rec.key(), rec);
        }
        let count = map.len();
        let body = serde_json::to_string_pretty(&map)?;
        fs::write(path, body)?;
        Ok(count)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn upsert_orch_policy(
        &self,
        scope_key: &str,
        mode: &str,
        silent: bool,
        routing_scope: &str,
        stop_gate: bool,
        gate_cmd: &str,
        updated_at_ms: i64,
    ) -> Result<(), rusqlite::Error> {
        self.conn.execute(
            "INSERT OR REPLACE INTO orch_policies
                (scope_key, mode, silent, routing_scope, stop_gate, gate_cmd, updated_at_ms)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![
                scope_key,
                mode,
                i64::from(silent),
                routing_scope,
                i64::from(stop_gate),
                gate_cmd,
                updated_at_ms
            ],
        )?;
        Ok(())
    }

    #[allow(clippy::type_complexity)]
    pub fn list_orch_policies(
        &self,
    ) -> Result<Vec<(String, String, bool, String, bool, String, i64)>, rusqlite::Error> {
        let mut stmt = self.conn.prepare(
            "SELECT scope_key, mode, silent, routing_scope, stop_gate, gate_cmd, updated_at_ms
             FROM orch_policies
             ORDER BY scope_key ASC",
        )?;
        let rows = stmt.query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, i64>(2)? != 0,
                row.get::<_, String>(3)?,
                row.get::<_, i64>(4)? != 0,
                row.get::<_, String>(5)?,
                row.get::<_, i64>(6)?,
            ))
        })?;
        rows.collect()
    }

    #[allow(clippy::too_many_arguments)]
    pub fn upsert_orch_profile(
        &self,
        model_key: &str,
        aliases: &[String],
        scores: &BTreeMap<String, f64>,
        prefer_no_think: bool,
        notes: &str,
        source: &str,
        updated_at_ms: i64,
    ) -> Result<(), rusqlite::Error> {
        let aliases_json = serde_json::to_string(aliases).unwrap_or_else(|_| "[]".to_string());
        let scores_json = serde_json::to_string(scores).unwrap_or_else(|_| "{}".to_string());
        self.conn.execute(
            "INSERT OR REPLACE INTO orch_profiles
                (model_key, aliases_json, scores_json, prefer_no_think, notes, source, updated_at_ms)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![
                model_key,
                aliases_json,
                scores_json,
                i64::from(prefer_no_think),
                notes,
                source,
                updated_at_ms
            ],
        )?;
        Ok(())
    }

    pub fn delete_orch_profile(&self, model_key: &str) -> Result<bool, rusqlite::Error> {
        let deleted = self.conn.execute(
            "DELETE FROM orch_profiles WHERE model_key = ?1",
            params![model_key],
        )?;
        Ok(deleted > 0)
    }

    #[allow(clippy::type_complexity)]
    pub fn list_orch_profiles(
        &self,
    ) -> Result<
        Vec<(
            String,
            Vec<String>,
            BTreeMap<String, f64>,
            bool,
            String,
            String,
            i64,
        )>,
        rusqlite::Error,
    > {
        let mut stmt = self.conn.prepare(
            "SELECT model_key, aliases_json, scores_json, prefer_no_think, notes, source, updated_at_ms
             FROM orch_profiles
             ORDER BY model_key ASC",
        )?;
        let rows = stmt.query_map([], |row| {
            let model_key: String = row.get(0)?;
            let aliases_json: String = row.get(1)?;
            let scores_json: String = row.get(2)?;
            let prefer_no_think = row.get::<_, i64>(3)? != 0;
            let notes: String = row.get(4)?;
            let source: String = row.get(5)?;
            let updated_at_ms: i64 = row.get(6)?;
            let aliases: Vec<String> = serde_json::from_str(&aliases_json).unwrap_or_default();
            let scores: BTreeMap<String, f64> =
                serde_json::from_str(&scores_json).unwrap_or_default();
            Ok((
                model_key,
                aliases,
                scores,
                prefer_no_think,
                notes,
                source,
                updated_at_ms,
            ))
        })?;
        rows.collect()
    }

    pub fn insert_coding_eval(&self, rec: &CodingEvalRecord) -> Result<(), rusqlite::Error> {
        self.conn.execute(
            "INSERT INTO orch_coding_evals
                (ts, node, model_id, backend, task_type, no_think, attempts,
                 attempt_1_pass, final_pass, elapsed_s, prompt_tokens,
                 completion_tokens, effective_tok_s, verify_cmd)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)",
            params![
                rec.ts,
                rec.node,
                rec.model_id,
                rec.backend,
                rec.task_type,
                i64::from(rec.no_think),
                i64::from(rec.attempts),
                i64::from(rec.attempt_1_pass),
                i64::from(rec.final_pass),
                rec.elapsed_s,
                rec.prompt_tokens as i64,
                rec.completion_tokens as i64,
                rec.effective_tok_s,
                rec.verify_cmd
            ],
        )?;
        Ok(())
    }

    pub fn count_coding_evals(&self) -> Result<usize, rusqlite::Error> {
        let count: i64 = self
            .conn
            .query_row("SELECT COUNT(*) FROM orch_coding_evals", [], |r| r.get(0))?;
        Ok(count.max(0) as usize)
    }

    pub fn load_coding_evals_from_db(&self) -> Result<Vec<CodingEvalRecord>, rusqlite::Error> {
        let mut stmt = self.conn.prepare(
            "SELECT ts, node, model_id, backend, task_type, no_think, attempts,
                    attempt_1_pass, final_pass, elapsed_s, prompt_tokens,
                    completion_tokens, effective_tok_s, verify_cmd
             FROM orch_coding_evals
             ORDER BY id ASC",
        )?;
        let rows = stmt.query_map([], |row| {
            Ok(CodingEvalRecord {
                ts: row.get(0)?,
                node: row.get(1)?,
                model_id: row.get(2)?,
                backend: row.get(3)?,
                task_type: row.get(4)?,
                no_think: row.get::<_, i64>(5)? != 0,
                attempts: row.get::<_, i64>(6)?.max(0) as u32,
                attempt_1_pass: row.get::<_, i64>(7)? != 0,
                final_pass: row.get::<_, i64>(8)? != 0,
                elapsed_s: row.get(9)?,
                prompt_tokens: row.get::<_, i64>(10)?.max(0) as u64,
                completion_tokens: row.get::<_, i64>(11)?.max(0) as u64,
                effective_tok_s: row.get(12)?,
                verify_cmd: row.get(13)?,
            })
        })?;
        rows.collect()
    }

    pub fn upsert_scheduled_task(
        &self,
        task: &crate::tasks::ScheduledTaskRecord,
    ) -> Result<(), rusqlite::Error> {
        let payload = serde_json::to_string(task).unwrap_or_else(|_| "{}".to_string());
        self.conn.execute(
            "INSERT OR REPLACE INTO scheduled_tasks (id, payload_json, updated_at_ms)
             VALUES (?1, ?2, ?3)",
            params![task.id, payload, task.updated_at_ms],
        )?;
        Ok(())
    }

    pub fn list_scheduled_tasks(
        &self,
    ) -> Result<Vec<crate::tasks::ScheduledTaskRecord>, rusqlite::Error> {
        let mut stmt = self.conn.prepare(
            "SELECT payload_json FROM scheduled_tasks ORDER BY updated_at_ms DESC",
        )?;
        let rows = stmt.query_map([], |row| row.get::<_, String>(0))?;
        let mut out = Vec::new();
        for raw in rows {
            if let Ok(text) = raw
                && let Ok(rec) = serde_json::from_str::<crate::tasks::ScheduledTaskRecord>(&text)
            {
                out.push(rec);
            }
        }
        Ok(out)
    }

    pub fn delete_scheduled_task(&self, id: &str) -> Result<bool, rusqlite::Error> {
        let deleted = self
            .conn
            .execute("DELETE FROM scheduled_tasks WHERE id = ?1", params![id])?;
        Ok(deleted > 0)
    }

    pub fn import_legacy_orch_files_if_empty(
        &self,
        evals_jsonl: &Path,
        profiles_json: &Path,
    ) -> (usize, usize) {
        let mut imported_evals = 0usize;
        if self.count_coding_evals().unwrap_or(1) == 0
            && let Ok(raw) = fs::read_to_string(evals_jsonl)
        {
            for line in raw.lines() {
                let trimmed = line.trim();
                if trimmed.is_empty() {
                    continue;
                }
                if let Ok(rec) = serde_json::from_str::<CodingEvalRecord>(trimmed)
                    && !rec.model_id.trim().is_empty()
                    && self.insert_coding_eval(&rec).is_ok()
                {
                    imported_evals += 1;
                }
            }
        }

        let mut imported_profiles = 0usize;
        let profiles_empty = self
            .conn
            .query_row("SELECT COUNT(*) FROM orch_profiles", [], |r| {
                r.get::<_, i64>(0)
            })
            .map(|c| c == 0)
            .unwrap_or(false);
        if profiles_empty {
            let profiles = load_model_profiles(profiles_json);
            for (model_key, entry) in profiles {
                if self
                    .upsert_orch_profile(
                        &model_key,
                        &entry.aliases,
                        &entry.scores,
                        entry.prefer_no_think,
                        &entry.notes,
                        &entry.source,
                        0,
                    )
                    .is_ok()
                {
                    imported_profiles += 1;
                }
            }
        }

        (imported_evals, imported_profiles)
    }
}

// ---------------------------------------------------------------------------
// Real-world Coding Evals (`coding_evals.jsonl`) & Learned Model Profiles
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct CodingEvalRecord {
    pub ts: String,
    pub node: String,
    pub model_id: String,
    pub backend: String,
    pub task_type: String,
    pub no_think: bool,
    pub attempts: u32,
    pub attempt_1_pass: bool,
    pub final_pass: bool,
    pub elapsed_s: f64,
    pub prompt_tokens: u64,
    pub completion_tokens: u64,
    pub effective_tok_s: f64,
    pub verify_cmd: String,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct CodingTaskBreakdown {
    pub runs: usize,
    pub attempt_1_pass_rate: f64,
    pub final_pass_rate: f64,
    pub avg_attempts: f64,
    pub avg_effective_tok_s: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile_score: Option<f64>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ModelProfileEntry {
    pub aliases: Vec<String>,
    pub notes: String,
    pub prefer_no_think: bool,
    pub scores: BTreeMap<String, f64>,
    pub source: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct CodingEvalSummary {
    pub model_id: String,
    pub display_name: String,
    pub aliases: Vec<String>,
    pub runs: usize,
    pub attempt_1_pass_rate: f64,
    pub final_pass_rate: f64,
    pub avg_attempts: f64,
    pub avg_effective_tok_s: f64,
    pub total_output_tokens: u64,
    pub by_task: BTreeMap<String, CodingTaskBreakdown>,
    pub best_tasks: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_run: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile_notes: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile_source: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prefer_no_think: Option<bool>,
}

/// Normalizes a raw model identifier from `coding_evals.jsonl`, benchmarks, or remote
/// endpoints into a stable provider/quant-agnostic key so runs from multiple nodes and
/// aliases aggregate together cleanly (100% model-agnostic; no hardcoded model names).
pub fn normalize_eval_model_key(raw: &str) -> String {
    let mut s = raw.trim().to_string();
    if let Some(rest) = s.strip_prefix("remote:")
        && let Some((_, tail)) = rest.split_once(':')
    {
        s = tail.trim().to_string();
    }
    let parts: Vec<&str> = s.split('/').filter(|p| !p.trim().is_empty()).collect();
    if parts.len() >= 2 {
        let last = parts[parts.len() - 1];
        let prev = parts[parts.len() - 2];
        if looks_like_quant_segment(last) {
            s = prev.to_string();
        } else {
            s = last.to_string();
        }
    }
    for ext in [".gguf", ".safetensors", ".strata"] {
        if let Some(base) = s.strip_suffix(ext) {
            s = base.to_string();
        }
    }
    s = s.trim().to_string();
    if s.is_empty() {
        raw.trim().to_ascii_lowercase()
    } else {
        s
    }
}

fn looks_like_quant_segment(seg: &str) -> bool {
    let u = seg.trim().to_ascii_uppercase();
    u.starts_with("UD-")
        || u.starts_with("IQ")
        || u.starts_with("FP4")
        || u.starts_with("FP8")
        || u.starts_with("FP16")
        || u.starts_with("BF16")
        || u.starts_with("NVFP")
        || u.starts_with("AWQ")
        || u.starts_with("GPTQ")
        || (u.starts_with('Q')
            && u.len() <= 12
            && u.chars().nth(1).is_some_and(|c| c.is_ascii_digit()))
}

fn canonical_lookup_token(s: &str) -> String {
    normalize_eval_model_key(s)
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .map(|c| c.to_ascii_lowercase())
        .collect()
}

/// Loads `model_profiles.json` cleanly; missing or malformed files return an empty map.
pub fn load_model_profiles(path: &Path) -> BTreeMap<String, ModelProfileEntry> {
    let Ok(raw) = fs::read_to_string(path) else {
        return BTreeMap::new();
    };
    serde_json::from_str::<BTreeMap<String, ModelProfileEntry>>(&raw).unwrap_or_default()
}

/// Appends one `CodingEvalRecord` as a single JSONL line to `evals_path`.
pub fn append_coding_eval(evals_path: &Path, record: &CodingEvalRecord) -> CoreResult<()> {
    if let Some(parent) = evals_path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent)?;
    }
    let mut line = serde_json::to_string(record)?;
    line.push('\n');
    let mut file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(evals_path)?;
    file.write_all(line.as_bytes())?;
    file.flush()?;
    Ok(())
}

/// Loads `coding_evals.jsonl` and `model_profiles.json` (either or both may be absent),
/// aggregating real-world coding evals per normalized model ID and enriching with learned
/// profile strengths and notes. Returns `(summaries, total_jsonl_records)`.
pub fn load_coding_evals_and_profiles(
    evals_path: &Path,
    profiles_path: &Path,
) -> (Vec<CodingEvalSummary>, usize) {
    let profiles = load_model_profiles(profiles_path);

    let mut records: Vec<CodingEvalRecord> = Vec::new();
    if let Ok(raw) = fs::read_to_string(evals_path) {
        for line in raw.lines() {
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            if let Ok(rec) = serde_json::from_str::<CodingEvalRecord>(trimmed)
                && !rec.model_id.trim().is_empty()
            {
                records.push(rec);
            }
        }
    }
    let total_records = records.len();
    let summaries = aggregate_coding_evals_with_profiles(&records, &profiles);
    (summaries, total_records)
}

/// Native workers record epoch milliseconds. Imported evaluations and
/// benchmarks may instead contain RFC3339 timestamps with an explicit offset.
pub fn observation_time(raw: &str) -> Option<chrono::DateTime<chrono::Utc>> {
    let raw = raw.trim();
    if let Ok(ms) = raw.parse::<i64>() {
        return chrono::DateTime::<chrono::Utc>::from_timestamp_millis(ms);
    }
    chrono::DateTime::parse_from_rfc3339(raw).ok().map(|ts| ts.to_utc())
}

/// Aggregates in-memory `CodingEvalRecord` rows (from SQLite or JSONL) alongside learned
/// model profiles into per-model `CodingEvalSummary` scorecards.
pub fn aggregate_coding_evals_with_profiles(
    records: &[CodingEvalRecord],
    profiles: &BTreeMap<String, ModelProfileEntry>,
) -> Vec<CodingEvalSummary> {
    let mut alias_to_canonical: BTreeMap<String, String> = BTreeMap::new();
    for (canonical, entry) in profiles {
        alias_to_canonical.insert(canonical_lookup_token(canonical), canonical.clone());
        for alias in &entry.aliases {
            let tok = canonical_lookup_token(alias);
            if !tok.is_empty() {
                alias_to_canonical.insert(tok, canonical.clone());
            }
        }
    }

    #[derive(Default)]
    struct TaskAccum {
        runs: usize,
        pass1: usize,
        final_pass: usize,
        attempts_sum: u64,
        tok_s_sum: f64,
        tok_s_count: usize,
    }

    #[derive(Default)]
    struct ModelAccum {
        display_name: String,
        runs: usize,
        pass1: usize,
        final_pass: usize,
        attempts_sum: u64,
        tok_s_sum: f64,
        tok_s_count: usize,
        total_output_tokens: u64,
        last_run: Option<chrono::DateTime<chrono::Utc>>,
        tasks: BTreeMap<String, TaskAccum>,
    }

    let mut accums: BTreeMap<String, ModelAccum> = BTreeMap::new();
    for rec in records {
        let norm = normalize_eval_model_key(&rec.model_id);
        let tok = canonical_lookup_token(&norm);
        let canonical = alias_to_canonical
            .get(&tok)
            .cloned()
            .unwrap_or_else(|| norm.clone());

        let entry = accums.entry(canonical.clone()).or_insert_with(|| ModelAccum {
            display_name: canonical.clone(),
            ..Default::default()
        });
        entry.runs += 1;
        if rec.attempt_1_pass {
            entry.pass1 += 1;
        }
        if rec.final_pass {
            entry.final_pass += 1;
        }
        let attempts = rec.attempts.max(1) as u64;
        entry.attempts_sum += attempts;
        if rec.effective_tok_s.is_finite() && rec.effective_tok_s > 0.0 {
            entry.tok_s_sum += rec.effective_tok_s;
            entry.tok_s_count += 1;
        }
        entry.total_output_tokens = entry
            .total_output_tokens
            .saturating_add(rec.completion_tokens);
        if let Some(ts) = observation_time(&rec.ts) {
            entry.last_run = entry.last_run.max(Some(ts));
        }

        let task_key = {
            let t = rec.task_type.trim().to_ascii_lowercase();
            if t.is_empty() { "code".to_string() } else { t }
        };
        let ta = entry.tasks.entry(task_key).or_default();
        ta.runs += 1;
        if rec.attempt_1_pass {
            ta.pass1 += 1;
        }
        if rec.final_pass {
            ta.final_pass += 1;
        }
        ta.attempts_sum += attempts;
        if rec.effective_tok_s.is_finite() && rec.effective_tok_s > 0.0 {
            ta.tok_s_sum += rec.effective_tok_s;
            ta.tok_s_count += 1;
        }
    }

    for canonical in profiles.keys() {
        accums
            .entry(canonical.clone())
            .or_insert_with(|| ModelAccum {
                display_name: canonical.clone(),
                ..Default::default()
            });
    }

    let mut summaries: Vec<CodingEvalSummary> = accums
        .into_iter()
        .map(|(canonical, acc)| {
            let profile = profiles.get(&canonical);
            let mut by_task: BTreeMap<String, CodingTaskBreakdown> = BTreeMap::new();
            for (task, ta) in &acc.tasks {
                let runs_f = ta.runs.max(1) as f64;
                by_task.insert(
                    task.clone(),
                    CodingTaskBreakdown {
                        runs: ta.runs,
                        attempt_1_pass_rate: ta.pass1 as f64 / runs_f,
                        final_pass_rate: ta.final_pass as f64 / runs_f,
                        avg_attempts: ta.attempts_sum as f64 / runs_f,
                        avg_effective_tok_s: if ta.tok_s_count > 0 {
                            ta.tok_s_sum / ta.tok_s_count as f64
                        } else {
                            0.0
                        },
                        profile_score: profile.and_then(|p| p.scores.get(task).copied()),
                    },
                );
            }
            if let Some(p) = profile {
                for (task, &score) in &p.scores {
                    by_task
                        .entry(task.clone())
                        .and_modify(|tb| tb.profile_score = Some(score))
                        .or_insert(CodingTaskBreakdown {
                            runs: 0,
                            attempt_1_pass_rate: 0.0,
                            final_pass_rate: 0.0,
                            avg_attempts: 0.0,
                            avg_effective_tok_s: 0.0,
                            profile_score: Some(score),
                        });
                }
            }

            let mut ranked: Vec<(String, f64)> = by_task
                .iter()
                .filter_map(|(task, tb)| {
                    if tb.runs > 0 {
                        Some((
                            task.clone(),
                            tb.attempt_1_pass_rate * 0.65 + tb.final_pass_rate * 0.35,
                        ))
                    } else {
                        tb.profile_score.map(|sc| (task.clone(), sc))
                    }
                })
                .collect();
            ranked.sort_by(|a, b| {
                b.1.partial_cmp(&a.1)
                    .unwrap_or(std::cmp::Ordering::Equal)
                    .then_with(|| a.0.cmp(&b.0))
            });
            let best_tasks: Vec<String> = ranked.into_iter().take(2).map(|(t, _)| t).collect();

            let (p1, pf, avg_att, avg_tps) = if acc.runs > 0 {
                let rf = acc.runs as f64;
                (
                    acc.pass1 as f64 / rf,
                    acc.final_pass as f64 / rf,
                    acc.attempts_sum as f64 / rf,
                    if acc.tok_s_count > 0 {
                        acc.tok_s_sum / acc.tok_s_count as f64
                    } else {
                        0.0
                    },
                )
            } else {
                (0.0, 0.0, 0.0, 0.0)
            };

            CodingEvalSummary {
                model_id: canonical.clone(),
                display_name: acc.display_name,
                aliases: profile.map(|p| p.aliases.clone()).unwrap_or_default(),
                runs: acc.runs,
                attempt_1_pass_rate: p1,
                final_pass_rate: pf,
                avg_attempts: avg_att,
                avg_effective_tok_s: avg_tps,
                total_output_tokens: acc.total_output_tokens,
                by_task,
                best_tasks,
                last_run: acc.last_run.map(|ts| {
                    ts.to_rfc3339_opts(chrono::SecondsFormat::AutoSi, true)
                }),
                profile_notes: profile
                    .map(|p| p.notes.trim().to_string())
                    .filter(|n| !n.is_empty()),
                profile_source: profile
                    .map(|p| p.source.trim().to_string())
                    .filter(|s| !s.is_empty()),
                prefer_no_think: profile.map(|p| p.prefer_no_think),
            }
        })
        .collect();

    summaries.sort_by(|a, b| {
        b.runs
            .cmp(&a.runs)
            .then_with(|| {
                b.attempt_1_pass_rate
                    .partial_cmp(&a.attempt_1_pass_rate)
                    .unwrap_or(std::cmp::Ordering::Equal)
            })
            .then_with(|| a.model_id.cmp(&b.model_id))
    });

    summaries
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample(ts: f64, gpu_busy: f64, power_w: f64) -> TelemetrySample {
        TelemetrySample {
            ts,
            gpu_busy,
            power_w,
            decode_tps: if gpu_busy > 50.0 { 42.5 } else { 0.0 },
            ..Default::default()
        }
    }

    #[test]
    fn disk_store_uses_wal_and_passes_quick_check() {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("telemetry.sqlite3");
        let store = TelemetryStore::open(&db_path).unwrap();
        assert_eq!(store.journal_mode().unwrap().to_ascii_lowercase(), "wal");
        assert!(store.quick_check().unwrap());
    }

    #[test]
    fn raw_insert_rollup_and_window_queries() {
        let mut store = TelemetryStore::open_in_memory().unwrap();
        // Minute 10 (600..660): 3 samples
        let batch = vec![
            sample(605.0, 20.0, 30.0),
            sample(625.0, 50.0, 60.0),
            sample(645.0, 80.0, 90.0),
            // Current minute 11 (660..720): should NOT be rolled up when now_ts = 680
            sample(665.0, 10.0, 15.0),
        ];
        assert_eq!(store.insert_samples_batch(&batch).unwrap(), 4);
        assert_eq!(store.raw_sample_count().unwrap(), 4);

        let rolled = store.rollup_completed_minutes(680.0).unwrap();
        assert_eq!(rolled, 1);
        assert_eq!(store.rollup_bucket_count().unwrap(), 1);

        let raw_1m = store
            .query_window(HistoryWindow::OneMin, 680.0, 30)
            .unwrap();
        assert!(!raw_1m.is_empty());

        let buckets_24h = store
            .query_window(HistoryWindow::TwentyFourHours, 680.0, 60)
            .unwrap();
        assert_eq!(buckets_24h.len(), 1);
        let b = &buckets_24h[0];
        assert_eq!(b.sample_count, 3);
        assert!((b.avg.gpu_busy - 50.0).abs() < 0.01);
        assert!((b.max.gpu_busy - 80.0).abs() < 0.01);
        assert!((b.min.gpu_busy - 20.0).abs() < 0.01);
        assert!((b.avg.power_w - 60.0).abs() < 0.01);
        assert!((b.max.power_w - 90.0).abs() < 0.01);
        assert!((b.min.power_w - 30.0).abs() < 0.01);

        // Window string parsing
        assert_eq!("1m".parse::<HistoryWindow>().unwrap(), HistoryWindow::OneMin);
        assert_eq!(
            "24h".parse::<HistoryWindow>().unwrap(),
            HistoryWindow::TwentyFourHours
        );
        assert!("99y".parse::<HistoryWindow>().is_err());
    }

    #[test]
    fn retention_pruning_removes_expired_rows_only() {
        let mut store = TelemetryStore::open_in_memory().unwrap();
        let now = 400.0 * 86_400.0;
        let old_raw = sample(now - 8.0 * 86_400.0, 10.0, 20.0);
        let keep_raw = sample(now - 2.0 * 86_400.0, 30.0, 40.0);
        let ancient_rollup_raw = sample(now - 370.0 * 86_400.0, 5.0, 10.0);

        store
            .insert_samples_batch(&[ancient_rollup_raw, old_raw, keep_raw])
            .unwrap();
        store.rollup_completed_minutes(now).unwrap();
        assert_eq!(store.rollup_bucket_count().unwrap(), 3);

        let (raw_del, rollup_del) = store
            .prune_retention(now, 7 * 86_400, 365 * 86_400)
            .unwrap();
        assert_eq!(raw_del, 2);
        assert_eq!(rollup_del, 1);
        assert_eq!(store.raw_sample_count().unwrap(), 1);
        assert_eq!(store.rollup_bucket_count().unwrap(), 2);
    }

    #[test]
    fn benchmarks_json_import_export_round_trip() {
        let dir = tempfile::tempdir().unwrap();
        let in_path = dir.path().join("model_benchmarks.json");
        let out_path = dir.path().join("exported.json");

        let fixture = r#"{
  "unsloth:Inkling-2-Mini": {
    "avg_power_w": 69.8,
    "context_tested": 4096,
    "decode_tok_s": 54.0,
    "display_name": "Inkling-2-Mini",
    "draft_accept_pct": 77.9,
    "elapsed_s": 13.3,
    "engine": "unsloth",
    "error": "",
    "joules_per_tok": 1.29,
    "last_tested": "2026-12-23T08:59:42-05:00",
    "model_id": "Inkling-2-Mini",
    "peak_mem_gb": 78.03,
    "prefill_tok_s": 122.3,
    "quant": "UD-Q4_K_XL",
    "size_gb": 17.49,
    "status": "PASSED",
    "tags": ["VISION", "DSPARK"],
    "tok_per_w": 0.774,
    "total_tokens": 256,
    "ttft_ms": 9017.6
  }
}"#;
        fs::write(&in_path, fixture).unwrap();

        let mut store = TelemetryStore::open_in_memory().unwrap();
        assert_eq!(store.import_benchmarks_json(&in_path).unwrap(), 1);

        let rec = store
            .get_benchmark("unsloth:Inkling-2-Mini")
            .unwrap()
            .unwrap();
        assert_eq!(rec.decode_tok_s, 54.0);
        assert_eq!(rec.tags, vec!["VISION", "DSPARK"]);
        assert_eq!(rec.status, "PASSED");

        assert_eq!(store.export_benchmarks_json(&out_path).unwrap(), 1);
        let re_parsed: BTreeMap<String, BenchmarkRecord> =
            serde_json::from_str(&fs::read_to_string(&out_path).unwrap()).unwrap();
        assert_eq!(re_parsed.get("unsloth:Inkling-2-Mini"), Some(&rec));
    }

    #[test]
    fn coding_eval_last_run_compares_instants_across_epochs_offsets_and_invalid_input() {
        let summaries = |times: &[&str]| {
            let records: Vec<_> = times.iter().map(|ts| CodingEvalRecord {
                ts: (*ts).into(), model_id: "demo".into(), ..Default::default()
            }).collect();
            aggregate_coding_evals_with_profiles(&records, &BTreeMap::new())
        };
        let times = ["1704067200123", "2024-01-01T02:00:00+02:00", "invalid"];
        assert_eq!(summaries(&times)[0].last_run.as_deref(), Some("2024-01-01T00:00:00.123Z"));
        let times = ["2023-12-31T23:01:00-01:00", "1704067200123"];
        assert_eq!(summaries(&times)[0].last_run.as_deref(), Some("2024-01-01T00:01:00Z"));
        assert!(summaries(&["invalid", ""])[0].last_run.is_none());
    }

    #[test]
    fn coding_evals_jsonl_aggregates_merges_profiles_and_handles_missing_files() {
        let dir = tempfile::tempdir().unwrap();
        let missing_evals = dir.path().join("missing.jsonl");
        let missing_profiles = dir.path().join("missing_profiles.json");
        let (empty, total) = load_coding_evals_and_profiles(&missing_evals, &missing_profiles);
        assert_eq!(total, 0);
        assert!(empty.is_empty());

        let evals_path = dir.path().join("coding_evals.jsonl");
        let profiles_path = dir.path().join("model_profiles.json");

        fs::write(
            &profiles_path,
            r#"{
  "Alpha-122B": {
    "aliases": ["org/Alpha-122B", "alpha-122b-q4"],
    "notes": "Reliable refactorer on remote GPUs.",
    "prefer_no_think": false,
    "scores": {"code": 0.91, "fix": 0.93, "security": 0.95, "test": 0.88},
    "source": "seeded",
    "updated_at": "2026-12-25T00:00:00Z"
  },
  "Beta-14B": {
    "aliases": ["beta14"],
    "notes": "Fast docs writer.",
    "prefer_no_think": true,
    "scores": {"markdown": 0.84, "code": 0.72},
    "source": "prior",
    "updated_at": "2026-12-25T00:00:00Z"
  }
}"#,
        )
        .unwrap();

        let mk_rec = |ts: &str,
                      node: &str,
                      model_id: &str,
                      task: &str,
                      attempts: u32,
                      p1: bool,
                      fin: bool,
                      toks: u64,
                      tps: f64| CodingEvalRecord {
            ts: ts.to_string(),
            node: node.to_string(),
            model_id: model_id.to_string(),
            backend: "openai".to_string(),
            task_type: task.to_string(),
            no_think: false,
            attempts,
            attempt_1_pass: p1,
            final_pass: fin,
            elapsed_s: 4.0,
            prompt_tokens: 500,
            completion_tokens: toks,
            effective_tok_s: tps,
            verify_cmd: "cargo test".to_string(),
        };

        append_coding_eval(
            &evals_path,
            &mk_rec(
                "2026-12-25T01:00:00Z",
                "tunnel",
                "org/Alpha-122B",
                "fix",
                1,
                true,
                true,
                400,
                40.0,
            ),
        )
        .unwrap();
        append_coding_eval(
            &evals_path,
            &mk_rec(
                "2026-12-25T01:05:00Z",
                "local",
                "Alpha-122B/UD-Q4_K_XL",
                "fix",
                2,
                false,
                true,
                600,
                30.0,
            ),
        )
        .unwrap();
        append_coding_eval(
            &evals_path,
            &mk_rec(
                "2026-12-25T01:10:00Z",
                "tunnel",
                "alpha-122b-q4",
                "security",
                1,
                true,
                true,
                500,
                50.0,
            ),
        )
        .unwrap();
        // Inject a malformed line to verify graceful resilience.
        let mut f = fs::OpenOptions::new().append(true).open(&evals_path).unwrap();
        use std::io::Write;
        writeln!(f, "{{not valid json").unwrap();

        let (summaries, total_records) = load_coding_evals_and_profiles(&evals_path, &profiles_path);
        assert_eq!(total_records, 3);
        assert_eq!(summaries.len(), 2);

        let alpha = summaries
            .iter()
            .find(|s| s.model_id == "Alpha-122B")
            .expect("Alpha-122B summary");
        assert_eq!(alpha.runs, 3);
        assert!((alpha.attempt_1_pass_rate - (2.0 / 3.0)).abs() < 0.001);
        assert!((alpha.final_pass_rate - 1.0).abs() < 0.001);
        assert!((alpha.avg_attempts - (4.0 / 3.0)).abs() < 0.001);
        assert!((alpha.avg_effective_tok_s - 40.0).abs() < 0.001);
        assert_eq!(alpha.total_output_tokens, 1500);
        assert_eq!(alpha.last_run.as_deref(), Some("2026-12-25T01:10:00Z"));
        assert_eq!(
            alpha.profile_notes.as_deref(),
            Some("Reliable refactorer on remote GPUs.")
        );
        assert_eq!(alpha.by_task["fix"].runs, 2);
        assert!((alpha.by_task["fix"].attempt_1_pass_rate - 0.5).abs() < 0.001);
        assert_eq!(alpha.by_task["fix"].profile_score, Some(0.93));
        assert_eq!(alpha.by_task["security"].runs, 1);
        assert!((alpha.by_task["security"].attempt_1_pass_rate - 1.0).abs() < 0.001);
        assert_eq!(alpha.best_tasks.first().map(String::as_str), Some("security"));

        // Profile-only model still surfaces cleanly with 0 runs and learned priors.
        let beta = summaries
            .iter()
            .find(|s| s.model_id == "Beta-14B")
            .expect("Beta-14B profile summary");
        assert_eq!(beta.runs, 0);
        assert_eq!(beta.prefer_no_think, Some(true));
        assert_eq!(beta.by_task["markdown"].profile_score, Some(0.84));
    }

    #[test]
    fn orch_policies_profiles_and_evals_crud_roundtrip() {
        let store = TelemetryStore::open_in_memory().unwrap();

        store
            .upsert_orch_policy(
                "workspace:/tmp/demo",
                "orchestrate",
                true,
                "local",
                true,
                "cargo test",
                123456,
            )
            .unwrap();
        let policies = store.list_orch_policies().unwrap();
        assert_eq!(policies.len(), 1);
        assert_eq!(policies[0].0, "workspace:/tmp/demo");
        assert_eq!(policies[0].1, "orchestrate");
        assert!(policies[0].2);
        assert_eq!(policies[0].3, "local");
        assert!(policies[0].4);
        assert_eq!(policies[0].5, "cargo test");
        assert_eq!(policies[0].6, 123456);

        let mut scores = BTreeMap::new();
        scores.insert("fix".to_string(), 0.91);
        store
            .upsert_orch_profile(
                "DemoModel",
                &["demo-alias".to_string()],
                &scores,
                true,
                "Fast helper",
                "empirical",
                999,
            )
            .unwrap();
        let profiles = store.list_orch_profiles().unwrap();
        assert_eq!(profiles.len(), 1);
        assert_eq!(profiles[0].0, "DemoModel");
        assert_eq!(profiles[0].1, vec!["demo-alias".to_string()]);
        assert_eq!(profiles[0].2.get("fix"), Some(&0.91));
        assert!(profiles[0].3);
        assert_eq!(profiles[0].4, "Fast helper");
        assert_eq!(profiles[0].5, "empirical");
        assert_eq!(profiles[0].6, 999);
        assert!(store.delete_orch_profile("DemoModel").unwrap());
        assert!(!store.delete_orch_profile("DemoModel").unwrap());
        assert!(store.list_orch_profiles().unwrap().is_empty());

        let rec = CodingEvalRecord {
            ts: "2026-12-25T10:00:00Z".to_string(),
            node: "node-a".to_string(),
            model_id: "DemoModel".to_string(),
            backend: "strata".to_string(),
            task_type: "fix".to_string(),
            no_think: true,
            attempts: 1,
            attempt_1_pass: true,
            final_pass: true,
            elapsed_s: 3.5,
            prompt_tokens: 120,
            completion_tokens: 80,
            effective_tok_s: 22.8,
            verify_cmd: "cargo test".to_string(),
        };
        store.insert_coding_eval(&rec).unwrap();
        assert_eq!(store.count_coding_evals().unwrap(), 1);
        let loaded = store.load_coding_evals_from_db().unwrap();
        assert_eq!(loaded, vec![rec]);
    }

    #[test]
    fn import_legacy_orch_files_if_empty_is_idempotent_and_safe() {
        let dir = tempfile::tempdir().unwrap();
        let evals_path = dir.path().join("coding_evals.jsonl");
        let profiles_path = dir.path().join("model_profiles.json");
        let store = TelemetryStore::open_in_memory().unwrap();

        // Missing files are a safe no-op.
        assert_eq!(
            store.import_legacy_orch_files_if_empty(&evals_path, &profiles_path),
            (0, 0)
        );

        let rec = CodingEvalRecord {
            ts: "2026-12-25T12:00:00Z".to_string(),
            node: "node-b".to_string(),
            model_id: "Legacy-7B".to_string(),
            backend: "ollama".to_string(),
            task_type: "code".to_string(),
            no_think: false,
            attempts: 2,
            attempt_1_pass: false,
            final_pass: true,
            elapsed_s: 5.0,
            prompt_tokens: 200,
            completion_tokens: 150,
            effective_tok_s: 30.0,
            verify_cmd: "pytest".to_string(),
        };
        append_coding_eval(&evals_path, &rec).unwrap();
        let mut f = fs::OpenOptions::new().append(true).open(&evals_path).unwrap();
        use std::io::Write;
        writeln!(f, "{{corrupt").unwrap();

        fs::write(
            &profiles_path,
            r#"{"Legacy-7B":{"aliases":["l7b"],"notes":"imported","prefer_no_think":true,"scores":{"code":0.88},"source":"legacy","updated_at":"2026-12-25T00:00:00Z"}}"#,
        )
        .unwrap();

        assert_eq!(
            store.import_legacy_orch_files_if_empty(&evals_path, &profiles_path),
            (1, 1)
        );
        // Second call is a no-op because tables are already populated.
        assert_eq!(
            store.import_legacy_orch_files_if_empty(&evals_path, &profiles_path),
            (0, 0)
        );
        assert_eq!(store.count_coding_evals().unwrap(), 1);
        assert_eq!(store.list_orch_profiles().unwrap().len(), 1);
    }
}
