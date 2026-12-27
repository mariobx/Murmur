use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::config::WakeLockMode;
use crate::engines::LocalEngineStatus;
use crate::fit::MemoryHeadroom;
use crate::swarm::SwarmEvent;
use crate::models::{BackendKind, UnifiedModelInfo};
use crate::store::{BenchmarkRecord, CodingEvalSummary, HistoryBucket};
use crate::telemetry::{HardwareSnapshot, HostProfile, InferenceMetrics};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BackendHealth {
    pub online: bool,
    pub models: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HealthResponse {
    pub status: String,
    pub provider: String,
    pub backends: BTreeMap<String, BackendHealth>,
    pub aliases_count: usize,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ModelsListResponse {
    pub object: String,
    pub data: Vec<UnifiedModelInfo>,
    pub backends: BTreeMap<String, BackendHealth>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AliasEntryInfo {
    pub alias: String,
    pub backend: BackendKind,
    pub folder: String,
    pub extra_aliases: Vec<String>,
    pub description: String,
    pub ready: bool,
    pub size_gb: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AliasesResponse {
    pub aliases: Vec<AliasEntryInfo>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SlotResidencyStatus {
    Hot,
    Warm,
    Idle,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ModelSlotInfo {
    pub id: String,
    pub display_name: String,
    pub backend: BackendKind,
    pub status: SlotResidencyStatus,
    pub vram_gb: f64,
    pub size_gb: f64,
    pub context_length: Option<u32>,
    pub decode_tps: f64,
    pub prefill_tps: f64,
    pub active_requests: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub node: Option<String>,
    #[serde(default)]
    pub ephemeral: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WakeLockStatus {
    pub mode: WakeLockMode,
    pub active: bool,
    pub inhibitor_who: String,
    pub error: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RemoteNodeStatus {
    /// Completion times of actual model-list checks. Cached reads never advance these.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checked_at_ms: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_success_ms: Option<i64>,
    #[serde(default)]
    pub consecutive_failures: u32,
    pub name: String,
    pub url: String,
    #[serde(default)]
    pub ephemeral: bool,
    /// True when loaded dynamically from `nodes.json` (read-only in config.toml).
    #[serde(default)]
    pub dynamic: bool,
    pub online: bool,
    #[serde(default)]
    pub latency_ms: f64,
    #[serde(default)]
    pub models: Vec<String>,
    #[serde(default)]
    pub active_requests: u32,
    #[serde(default)]
    pub decode_tps: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

impl RemoteNodeStatus {
    pub fn health_label(&self) -> &'static str {
        if self.online {
            "Online"
        } else if self.consecutive_failures >= 2 {
            "Offline"
        } else if self.consecutive_failures == 1 || self.error.as_deref() == Some("stale") {
            "Unconfirmed"
        } else {
            "Unknown"
        }
    }

    pub fn last_success_label(&self, now_ms: i64) -> String {
        let Some(at) = self.last_success_ms else {
            return "No recorded success".into();
        };
        if at > now_ms {
            return "Check time unavailable".into();
        }
        let seconds = now_ms.saturating_sub(at) / 1000;
        let age = match seconds {
            0..60 => format!("{seconds}s"),
            60..3600 => format!("{}m", seconds / 60),
            _ => format!("{}h", seconds / 3600),
        };
        format!("Last success {age} ago")
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DashboardSnapshot {
    pub ts_epoch: f64,
    pub host: HostProfile,
    pub hardware: HardwareSnapshot,
    pub headroom: MemoryHeadroom,
    pub inference: InferenceMetrics,
    pub wake_lock: WakeLockStatus,
    pub backends: BTreeMap<String, BackendHealth>,
    pub slots: Vec<ModelSlotInfo>,
    pub models: Vec<UnifiedModelInfo>,
    #[serde(default)]
    pub remote_nodes: Vec<RemoteNodeStatus>,
    #[serde(default)]
    pub local_engines: Vec<LocalEngineStatus>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CodingEvalsResponse {
    pub total_records: usize,
    pub summaries: Vec<CodingEvalSummary>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CodingEvalAppendResponse {
    pub ok: bool,
    pub total_records: usize,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HistoryResponse {
    pub window: String,
    pub buckets: Vec<HistoryBucket>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BenchmarksResponse {
    pub benchmarks: Vec<BenchmarkRecord>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelActionRequest {
    pub model: String,
    #[serde(default)]
    pub backend: Option<BackendKind>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelActionResponse {
    pub ok: bool,
    pub model: String,
    pub backend: BackendKind,
    pub message: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BenchmarkRunRequest {
    pub model: String,
    #[serde(default)]
    pub backend: Option<BackendKind>,
    #[serde(default)]
    pub max_tokens: Option<u32>,
    #[serde(default)]
    pub prompt: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BenchmarkRunResponse {
    pub ok: bool,
    pub record: BenchmarkRecord,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
#[allow(clippy::large_enum_variant)]
pub enum StreamEvent {
    Snapshot {
        snapshot: Box<DashboardSnapshot>,
    },
    TokenPeek {
        model: String,
        backend: BackendKind,
        token: String,
        decode_tps: f64,
        done: bool,
        /// Per-request stream ID so concurrent calls to the same model never interleave.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        request_id: Option<String>,
        /// Optional human-friendly source label (e.g. `Ornith #4 · 10.109.123.3`).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        source_label: Option<String>,
        /// Optional originating remote/ephemeral node name (e.g. `"colab"`, `"nyx"`).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        node: Option<String>,
    },
    BenchmarkProgress {
        model: String,
        stage: String,
        progress: f32,
    },
    Alert {
        level: String,
        message: String,
    },
    Swarm {
        event: SwarmEvent,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OpenAiErrorBody {
    pub message: String,
    #[serde(rename = "type")]
    pub error_type: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub param: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub code: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OpenAiErrorResponse {
    pub error: OpenAiErrorBody,
}

impl OpenAiErrorResponse {
    pub fn model_not_found(asked: &str) -> Self {
        Self {
            error: OpenAiErrorBody {
                message: format!(
                    "Unknown model '{asked}'. Call GET /v1/models to list available local models."
                ),
                error_type: "model_not_found".to_string(),
                param: Some("model".to_string()),
                code: Some("model_not_found".to_string()),
            },
        }
    }

    pub fn backend_unavailable(backend: BackendKind, url: &str, reason: &str) -> Self {
        Self {
            error: OpenAiErrorBody {
                message: format!("Backend '{backend}' unavailable at {url}: {reason}"),
                error_type: "backend_unavailable".to_string(),
                param: None,
                code: Some("backend_unavailable".to_string()),
            },
        }
    }
}
