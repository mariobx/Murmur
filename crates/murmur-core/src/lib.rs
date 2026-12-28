#![forbid(unsafe_code)]
// Helpers of the database code are unused without it.
#![cfg_attr(target_arch = "wasm32", allow(dead_code, unused_imports))]

#[cfg(not(target_arch = "wasm32"))]
mod accounts;
#[cfg(not(target_arch = "wasm32"))]
pub use accounts::{ACCOUNT_VENDORS, AgentAccount, ApiAccount};
pub mod api;
pub mod config;
pub mod engines;
pub mod error;
pub mod fit;
pub mod swarm;
pub mod models;
pub mod orchestrator;
pub mod providers;
pub mod store;
pub mod tasks;
pub mod telemetry;
pub mod traces;

pub use api::{
    AliasEntryInfo, AliasesResponse, BackendHealth, BenchmarkRunRequest, BenchmarkRunResponse,
    BenchmarksResponse, CodingEvalAppendResponse, CodingEvalsResponse, DashboardSnapshot,
    HealthResponse, HistoryResponse, ModelActionRequest, ModelActionResponse, ModelSlotInfo,
    ModelsListResponse, OpenAiErrorBody, OpenAiErrorResponse, RemoteNodeStatus,
    SlotResidencyStatus, StreamEvent, WakeLockStatus,
};
pub use config::{
    AppConfig, BackendConfig, RemoteNode, RemoteProtocol, SecretString, StorageConfig, UiConfig,
    WakeLockMode, load_dynamic_nodes,
};
pub use engines::{
    AutoConfigureFilePreview, AutoConfigureRequest, AutoConfigureResponse, ColabConnectRequest,
    ColabConnectResponse, ColabLaunchRequest, ColabLaunchResponse, ColabModelPreset,
    ColabPresetsResponse, ColabStopRequest, ColabStopResponse, GCLOUD_ADC_ENV_MARKER,
    GoogleCloudStatusResponse, GoogleLoginResponse, LocalEnginePreset, LocalEngineStatus,
    OnboardingStatusResponse, ProviderTestRequest, ProviderTestResponse, SecretActionResponse,
    SecretSaveRequest, SecretsListResponse, default_local_engine_presets, delete_secret_env_var,
    list_secret_env_keys, save_secret_env_var, validate_env_key,
};
pub use error::{CoreError, CoreResult};
pub use fit::{
    DEFAULT_KV_OVERHEAD_FACTOR, FITS_MARGIN_RATIO, FitEvaluation, MemoryFitStatus, MemoryHeadroom,
    evaluate_model_fit,
};
pub use swarm::{
    MURMUR_HDR_AGENT, MURMUR_HDR_ATTEMPT, MURMUR_HDR_CORRELATION, MURMUR_HDR_GOAL,
    MURMUR_HDR_ORCHESTRATOR, MURMUR_HDR_PARENT, MURMUR_HDR_REASON, MURMUR_HDR_SESSION,
    MURMUR_HDR_TASK, MURMUR_HDR_WORKSPACE, SwarmEvent, SwarmEventIngestRequest,
    PeerAccess, SwarmEventIngestResponse, SwarmOrchestratorState, SwarmPhase, SwarmRunSummary,
    SwarmSnapshotResponse, SwarmTokenKind, compose_orchestrator_id, normalize_harness_name,
    split_orchestrator_id, truncate_utf8, workspace_basename,
};
pub use models::{
    BackendKind, BackendProbeState, BackendProbes, FolderReadiness, ModelRegistry,
    ModelRegistryEntry, ModelType, RouteDecision, UnifiedModelInfo, default_registry,
    scan_folder_readiness, scan_folder_readiness_with_threshold,
};
pub use orchestrator::{
    HarnessConnectRequest, HarnessConnectResponse, HarnessKind, HarnessStatus,
    ModelCapabilityPrior, OrchestrateAttemptSummary, OrchestrateBatchRequest,
    OrchestrateBatchResponse, OrchestrateEditMode, OrchestrateFileRequest,
    OrchestrateFileResponse, OrchestrateJobProgress, OrchestrateJobStatus,
    OrchestrateJobsResponse, OrchestrateSpawnResponse, OrchestratorMode, OrchestratorModeResponse,
    OrchestratorModeUpdateRequest, ProfileSetRequest, RouteCandidate, RouteRecommendationResponse,
    RoutingScope, SubscriptionBridgeKind, SubscriptionBridgeStatus, TaskKind, WorkspacePolicy,
    canonical_model_key,
};
pub use providers::{
    OrchestratorPreset, ProviderPreset, ProviderStatusEntry, ProvidersResponse, SdkConnectSnippet,
    default_orchestrator_presets, default_provider_presets, default_sdk_snippets,
    evaluate_provider_statuses,
};
#[cfg(not(target_arch = "wasm32"))]
pub use store::TelemetryStore;
pub use store::{
    BenchmarkRecord, CodingEvalRecord, CodingEvalSummary, CodingTaskBreakdown, HistoryBucket,
    HistoryWindow, METRIC_COLUMNS, ModelProfileEntry, TelemetrySample,
    aggregate_coding_evals_with_profiles, append_coding_eval, load_coding_evals_and_profiles,
    load_model_profiles, normalize_eval_model_key,
};
pub use tasks::{
    ScheduleTaskRequest, ScheduledTaskRecord, TaskActionKind, TaskActionRequest,
    TaskActionResponse, TaskOrbState, TaskTriggerKind, TasksListResponse, compute_next_run_ms,
    format_countdown,
};
pub use telemetry::{
    BatteryStatus, HardwareSnapshot, HostProfile, InferenceMetrics, SensorKind, SensorReading,
    SysfsRoots, TelemetryCollector, ZfsArcStats, detect_host_profile,
};
pub use traces::{
    CloudPriceTier, CloudSavingsEstimate, LlmSpanRecord, LlmSpanSummary, TraceAnalyticsResponse,
    TraceBreakdownRow, TraceDetailResponse, TraceFacets, TraceFilter, TraceHardwareContext,
    TraceHardwarePoint, TracePruneResponse, TraceTimeBucket, TracesListResponse,
    default_cloud_price_tiers, estimate_cloud_cost_usd,
};
