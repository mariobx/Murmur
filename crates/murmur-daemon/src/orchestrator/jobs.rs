#![forbid(unsafe_code)]

//! Event-driven registry for asynchronous (`background: true`) orchestration jobs.
//!
//! Uses `tokio::sync::Notify` so `orchestrate_jobs(action="wait")` wakes the exact
//! millisecond a worker finishes with zero polling turns and zero idle CPU spin.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use murmur_core::{
    OrchestrateBatchRequest, OrchestrateFileRequest, OrchestrateFileResponse,
    OrchestrateJobProgress, OrchestrateJobStatus, OrchestrateJobsResponse, truncate_utf8,
};
use tokio::sync::Notify;

use crate::state::DaemonState;

const MAX_RETAINED_FINISHED_JOBS: usize = 200;
const FINISHED_JOB_TTL: Duration = Duration::from_secs(3600);
pub const DEFAULT_WAIT_TIMEOUT_SECS: u64 = 55;
pub const MAX_WAIT_TIMEOUT_SECS: u64 = 120;

struct JobEntry {
    job_id: String,
    target: String,
    agent_name: Option<String>,
    status: OrchestrateJobStatus,
    started_at: Instant,
    finished_at: Option<Instant>,
    node: String,
    model: String,
    attempt: u32,
    phase: String,
    effective_tok_s: f64,
    lines_written: usize,
    content_chars: usize,
    reasoning_chars: usize,
    result: Option<OrchestrateFileResponse>,
    error: Option<String>,
    abort_handle: Option<tokio::task::AbortHandle>,
}

impl JobEntry {
    fn to_progress(&self, now: Instant, compact: bool) -> OrchestrateJobProgress {
        let elapsed_ms = self
            .finished_at
            .unwrap_or(now)
            .saturating_duration_since(self.started_at)
            .as_millis() as u64;
        let error = if compact {
            self.error.as_deref().map(|e| truncate_utf8(e, 240))
        } else {
            self.error.clone()
        };
        OrchestrateJobProgress {
            job_id: self.job_id.clone(),
            status: self.status,
            target: self.target.clone(),
            agent_name: self.agent_name.clone(),
            node: self.node.clone(),
            model: self.model.clone(),
            attempt: self.attempt,
            phase: self.phase.clone(),
            elapsed_ms,
            effective_tok_s: self.effective_tok_s,
            lines_written: self.lines_written,
            content_chars: self.content_chars,
            reasoning_chars: self.reasoning_chars,
            result: if compact { None } else { self.result.clone() },
            error,
        }
    }
}

#[derive(Default)]
struct JobStore {
    jobs: HashMap<String, JobEntry>,
    order: Vec<String>,
}

impl JobStore {
    fn prune(&mut self, now: Instant) {
        self.jobs.retain(|_, entry| {
            if !entry.status.is_terminal() {
                return true;
            }
            entry
                .finished_at
                .is_none_or(|t| now.saturating_duration_since(t) <= FINISHED_JOB_TTL)
        });

        let finished_count = self
            .jobs
            .values()
            .filter(|e| e.status.is_terminal())
            .count();
        if finished_count > MAX_RETAINED_FINISHED_JOBS {
            let excess = finished_count - MAX_RETAINED_FINISHED_JOBS;
            let mut to_remove: Vec<(Instant, String)> = self
                .jobs
                .iter()
                .filter(|(_, e)| e.status.is_terminal())
                .map(|(id, e)| (e.finished_at.unwrap_or(e.started_at), id.clone()))
                .collect();
            to_remove.sort_by_key(|(ts, _)| *ts);
            for (_, id) in to_remove.into_iter().take(excess) {
                self.jobs.remove(&id);
            }
        }

        self.order.retain(|id| self.jobs.contains_key(id));
    }
}

/// In-memory registry of background orchestration jobs owned by `DaemonState`.
pub struct OrchestrateJobRegistry {
    inner: Mutex<JobStore>,
    notify: Arc<Notify>,
    next_id: AtomicU64,
}

impl Default for OrchestrateJobRegistry {
    fn default() -> Self {
        Self::new()
    }
}

impl OrchestrateJobRegistry {
    pub fn new() -> Self {
        Self {
            inner: Mutex::new(JobStore::default()),
            notify: Arc::new(Notify::new()),
            next_id: AtomicU64::new(1),
        }
    }

    fn allocate_job(&self, target: &str, agent_name: Option<String>) -> String {
        let seq = self.next_id.fetch_add(1, Ordering::Relaxed);
        let job_id = format!("job-{seq}");
        let entry = JobEntry {
            job_id: job_id.clone(),
            target: target.to_string(),
            agent_name,
            status: OrchestrateJobStatus::Running,
            started_at: Instant::now(),
            finished_at: None,
            node: String::new(),
            model: String::new(),
            attempt: 0,
            phase: "queued".to_string(),
            effective_tok_s: 0.0,
            lines_written: 0,
            content_chars: 0,
            reasoning_chars: 0,
            result: None,
            error: None,
            abort_handle: None,
        };
        let mut store = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        store.prune(Instant::now());
        store.order.push(job_id.clone());
        store.jobs.insert(job_id.clone(), entry);
        job_id
    }

    fn set_abort_handle(&self, job_id: &str, handle: tokio::task::AbortHandle) {
        let mut store = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(entry) = store.jobs.get_mut(job_id) {
            if entry.status == OrchestrateJobStatus::Cancelled {
                handle.abort();
            } else if !entry.status.is_terminal() {
                entry.abort_handle = Some(handle);
            }
        }
    }

    /// Spawn a single-file orchestration job asynchronously and return its `job_id` immediately.
    pub fn spawn_file_job(
        &self,
        state: Arc<DaemonState>,
        mut req: OrchestrateFileRequest,
    ) -> String {
        req.background = false;
        let job_id = self.allocate_job(&req.target, req.agent_name.clone());
        let jid_task = job_id.clone();
        let state_task = Arc::clone(&state);

        let handle = tokio::spawn(async move {
            let resp = crate::orchestrator::worker::run_orchestrate_file_tracked(
                Arc::clone(&state_task),
                req,
                Some(jid_task.clone()),
            )
            .await;
            state_task.orchestrate_jobs.complete_job(&jid_task, resp);
        });
        self.set_abort_handle(&job_id, handle.abort_handle());
        job_id
    }

    /// Spawn every task in an `OrchestrateBatchRequest` with node-aware concurrency limits,
    /// registering every task in this registry and returning both `job_id`s and `JoinHandle`s
    /// so both async (`background=true`) and sync (`background=false`) batches stay inspectable.
    pub async fn spawn_batch_jobs_with_handles(
        &self,
        state: Arc<DaemonState>,
        req: &OrchestrateBatchRequest,
    ) -> (Vec<String>, Vec<tokio::task::JoinHandle<OrchestrateFileResponse>>) {
        let max_parallel = req
            .max_parallel
            .unwrap_or(crate::orchestrator::worker::DEFAULT_BATCH_PARALLEL)
            .clamp(1, crate::orchestrator::worker::MAX_BATCH_PARALLEL);
        let limiter = Arc::new(
            crate::orchestrator::worker::BatchConcurrencyLimiter::from_state(&state, max_parallel)
                .await,
        );

        let mut job_ids = Vec::with_capacity(req.tasks.len());
        let mut handles = Vec::with_capacity(req.tasks.len());
        for mut task in req.tasks.clone() {
            task.background = false;
            if task.workspace.trim().is_empty() {
                task.workspace = req.workspace.clone();
                task.exact_workspace |= req.exact_workspace;
            }
            let job_id = self.allocate_job(&task.target, task.agent_name.clone());
            job_ids.push(job_id.clone());

            let jid_task = job_id.clone();
            let state_task = Arc::clone(&state);
            let limiter_task = Arc::clone(&limiter);

            let handle = tokio::spawn(async move {
                let _guards = limiter_task.acquire_for_task(&task).await;
                let resp = crate::orchestrator::worker::run_orchestrate_file_tracked(
                    Arc::clone(&state_task),
                    task,
                    Some(jid_task.clone()),
                )
                .await;
                state_task.orchestrate_jobs.complete_job(&jid_task, resp.clone());
                resp
            });
            self.set_abort_handle(&job_id, handle.abort_handle());
            handles.push(handle);
        }
        (job_ids, handles)
    }

    /// Spawn every task in an `OrchestrateBatchRequest` asynchronously with node-aware
    /// concurrency limits, returning all `job_id`s immediately.
    pub async fn spawn_batch_jobs(
        &self,
        state: Arc<DaemonState>,
        req: OrchestrateBatchRequest,
    ) -> Vec<String> {
        let (job_ids, _handles) = self.spawn_batch_jobs_with_handles(state, &req).await;
        job_ids
    }

    /// Update live progress for an active job (called from `worker.rs`).
    #[allow(clippy::too_many_arguments)]
    pub fn update_progress(
        &self,
        job_id: &str,
        node: &str,
        model: &str,
        attempt: u32,
        phase: &str,
        content_chars: usize,
        reasoning_chars: usize,
    ) {
        let mut store = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(entry) = store.jobs.get_mut(job_id)
            && !entry.status.is_terminal()
        {
            if !node.is_empty() {
                entry.node = node.to_string();
            }
            if !model.is_empty() {
                entry.model = model.to_string();
            }
            if attempt > 0 {
                entry.attempt = attempt;
            }
            entry.phase = phase.to_string();
            entry.content_chars = content_chars;
            entry.reasoning_chars = reasoning_chars;
        }
    }

    /// Mark a job terminal with its final `OrchestrateFileResponse` and wake all waiters.
    pub fn complete_job(&self, job_id: &str, resp: OrchestrateFileResponse) {
        let now = Instant::now();
        {
            let mut store = self
                .inner
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some(entry) = store.jobs.get_mut(job_id) {
                if entry.status == OrchestrateJobStatus::Cancelled {
                    return;
                }
                entry.status = if resp.ok {
                    OrchestrateJobStatus::Completed
                } else {
                    OrchestrateJobStatus::Failed
                };
                entry.finished_at = Some(now);
                entry.node = resp.node.clone();
                entry.model = resp.model.clone();
                entry.attempt = resp.attempts;
                entry.effective_tok_s = (resp.effective_tok_s * 10.0).round() / 10.0;
                entry.lines_written = resp.lines_written;
                entry.phase = if resp.ok {
                    "done".to_string()
                } else {
                    "failed".to_string()
                };
                entry.error = resp.error.clone();
                entry.result = Some(resp);
                entry.abort_handle = None;
            }
            store.prune(now);
        }
        self.notify.notify_waiters();
    }

    fn build_response(
        store: &JobStore,
        ids: &[String],
        timed_out: bool,
        compact: bool,
        now: Instant,
    ) -> OrchestrateJobsResponse {
        let mut jobs = Vec::with_capacity(ids.len());
        let mut completed_count = 0usize;
        let mut running_count = 0usize;
        let mut failed_count = 0usize;
        let mut cancelled_count = 0usize;

        for id in ids {
            if let Some(entry) = store.jobs.get(id) {
                match entry.status {
                    OrchestrateJobStatus::Running => running_count += 1,
                    OrchestrateJobStatus::Completed => completed_count += 1,
                    OrchestrateJobStatus::Failed => failed_count += 1,
                    OrchestrateJobStatus::Cancelled => cancelled_count += 1,
                }
                jobs.push(entry.to_progress(now, compact));
            }
        }

        OrchestrateJobsResponse {
            ok: !jobs.is_empty() || ids.is_empty(),
            completed_count,
            running_count,
            failed_count,
            cancelled_count,
            timed_out,
            jobs,
        }
    }

    fn resolve_target_ids(store: &JobStore, requested: &[String], prefer_running: bool) -> Vec<String> {
        if !requested.is_empty() {
            let mut seen = HashSet::new();
            let mut out = Vec::with_capacity(requested.len());
            for id in requested {
                let trimmed = id.trim();
                if !trimmed.is_empty() && seen.insert(trimmed.to_string()) {
                    out.push(trimmed.to_string());
                }
            }
            return out;
        }
        if prefer_running {
            let running: Vec<String> = store
                .order
                .iter()
                .filter(|id| {
                    store
                        .jobs
                        .get(*id)
                        .is_some_and(|e| !e.status.is_terminal())
                })
                .cloned()
                .collect();
            if !running.is_empty() {
                return running;
            }
        }
        store.order.iter().rev().take(50).cloned().collect()
    }

    /// Return current status for specified `job_ids` (or all tracked jobs if empty).
    pub fn status(&self, job_ids: &[String], compact: bool) -> OrchestrateJobsResponse {
        let now = Instant::now();
        let mut store = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        store.prune(now);
        let ids = Self::resolve_target_ids(&store, job_ids, false);
        Self::build_response(&store, &ids, false, compact, now)
    }

    /// List all tracked orchestration jobs (newest first, up to 50).
    pub fn list(&self, compact: bool) -> OrchestrateJobsResponse {
        self.status(&[], compact)
    }

    /// Cancel running jobs, aborting their Tokio tasks so upstream SSE streams drop immediately.
    pub fn cancel(&self, job_ids: &[String], compact: bool) -> OrchestrateJobsResponse {
        let now = Instant::now();
        let mut cancelled_any = false;
        let resp = {
            let mut store = self
                .inner
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let ids = Self::resolve_target_ids(&store, job_ids, true);
            for id in &ids {
                if let Some(entry) = store.jobs.get_mut(id)
                    && !entry.status.is_terminal()
                {
                    if let Some(handle) = entry.abort_handle.take() {
                        handle.abort();
                    }
                    entry.status = OrchestrateJobStatus::Cancelled;
                    entry.phase = "cancelled".to_string();
                    entry.finished_at = Some(now);
                    entry.error = Some("cancelled by caller".to_string());
                    cancelled_any = true;
                }
            }
            Self::build_response(&store, &ids, false, compact, now)
        };
        if cancelled_any {
            self.notify.notify_waiters();
        }
        resp
    }

    /// Block efficiently on `Notify` until either ANY (`wait_all == false`) or ALL (`wait_all == true`)
    /// watched jobs reach a terminal state, or until `timeout_secs` elapses.
    pub async fn wait(
        &self,
        job_ids: &[String],
        wait_all: bool,
        timeout_secs: Option<u64>,
        compact: bool,
    ) -> OrchestrateJobsResponse {
        let wait_secs = timeout_secs
            .unwrap_or(DEFAULT_WAIT_TIMEOUT_SECS)
            .clamp(1, MAX_WAIT_TIMEOUT_SECS);
        let deadline = Instant::now() + Duration::from_secs(wait_secs);

        let watched_ids: Vec<String> = {
            let mut store = self
                .inner
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            store.prune(Instant::now());
            Self::resolve_target_ids(&store, job_ids, true)
        };

        if watched_ids.is_empty() {
            return OrchestrateJobsResponse {
                ok: true,
                completed_count: 0,
                running_count: 0,
                failed_count: 0,
                cancelled_count: 0,
                timed_out: false,
                jobs: Vec::new(),
            };
        }

        loop {
            // Register waiter BEFORE locking so no completion notification can slip through.
            let notified = self.notify.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();

            let now = Instant::now();
            let maybe_done = {
                let store = self
                    .inner
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                let snap = Self::build_response(&store, &watched_ids, false, compact, now);
                let any_terminal =
                    snap.completed_count + snap.failed_count + snap.cancelled_count > 0;
                let satisfied = if wait_all {
                    snap.running_count == 0
                } else {
                    any_terminal || snap.running_count == 0
                };
                if satisfied { Some(snap) } else { None }
            };

            if let Some(resp) = maybe_done {
                return resp;
            }

            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                let store = self
                    .inner
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                return Self::build_response(&store, &watched_ids, true, compact, Instant::now());
            }

            tokio::select! {
                _ = &mut notified => {}
                _ = tokio::time::sleep(remaining) => {
                    let store = self
                        .inner
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    return Self::build_response(&store, &watched_ids, true, compact, Instant::now());
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_resp(target: &str, ok: bool) -> OrchestrateFileResponse {
        OrchestrateFileResponse {
            ok,
            target: target.to_string(),
            node: "local".to_string(),
            model: "test-model".to_string(),
            attempts: 1,
            attempt_1_pass: ok,
            final_pass: ok,
            lines_written: if ok { 10 } else { 0 },
            elapsed_ms: 42,
            effective_tok_s: 50.0,
            verify_output: String::new(),
            error: if ok { None } else { Some("boom".to_string()) },
            rolled_back: false,
            history: Vec::new(),
        }
    }

    #[tokio::test]
    async fn wait_any_wakes_immediately_on_first_completion() {
        let reg = Arc::new(OrchestrateJobRegistry::new());
        let j1 = reg.allocate_job("a.rs", Some("w1".into()));
        let j2 = reg.allocate_job("b.rs", Some("w2".into()));

        let reg_bg = Arc::clone(&reg);
        let j1_bg = j1.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(25)).await;
            reg_bg.complete_job(&j1_bg, sample_resp("a.rs", true));
        });

        let start = Instant::now();
        let resp = reg.wait(&[j1.clone(), j2.clone()], false, Some(10), true).await;
        assert!(start.elapsed() < Duration::from_secs(2));
        assert!(resp.ok);
        assert!(!resp.timed_out);
        assert_eq!(resp.completed_count, 1);
        assert_eq!(resp.running_count, 1);
        assert_eq!(resp.jobs.len(), 2);
        assert_eq!(resp.jobs[0].status, OrchestrateJobStatus::Completed);
        assert_eq!(resp.jobs[0].lines_written, 10);
        assert!(resp.jobs[0].result.is_none(), "compact wait omits full result blob");
        assert_eq!(resp.jobs[1].status, OrchestrateJobStatus::Running);

        // Non-compact status includes full result
        let full = reg.status(&[j1], false);
        assert!(full.jobs[0].result.is_some());
    }

    #[tokio::test]
    async fn wait_all_waits_for_every_job_and_respects_timeout() {
        let reg = Arc::new(OrchestrateJobRegistry::new());
        let j1 = reg.allocate_job("a.rs", None);
        let j2 = reg.allocate_job("b.rs", None);

        reg.complete_job(&j1, sample_resp("a.rs", true));
        // j2 stays running -> wait_all with 1s timeout returns timed_out=true with live progress.
        let resp = reg.wait(&[j1.clone(), j2.clone()], true, Some(1), true).await;
        assert!(resp.timed_out);
        assert_eq!(resp.completed_count, 1);
        assert_eq!(resp.running_count, 1);

        // Complete j2 -> wait_all returns immediately.
        reg.complete_job(&j2, sample_resp("b.rs", false));
        let resp2 = reg.wait(&[j1, j2], true, Some(5), false).await;
        assert!(!resp2.timed_out);
        assert_eq!(resp2.completed_count, 1);
        assert_eq!(resp2.failed_count, 1);
        assert_eq!(resp2.running_count, 0);
        assert!(resp2.jobs[1].result.is_some());
    }

    #[tokio::test]
    async fn cancel_aborts_running_task_and_notifies_waiters() {
        let reg = Arc::new(OrchestrateJobRegistry::new());
        let j1 = reg.allocate_job("slow.rs", None);
        let dropped = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let dropped_c = Arc::clone(&dropped);

        struct DropGuard(Arc<std::sync::atomic::AtomicBool>);
        impl Drop for DropGuard {
            fn drop(&mut self) {
                self.0.store(true, Ordering::SeqCst);
            }
        }

        let handle = tokio::spawn(async move {
            let _guard = DropGuard(dropped_c);
            tokio::time::sleep(Duration::from_secs(60)).await;
        });
        reg.set_abort_handle(&j1, handle.abort_handle());

        let reg_c = Arc::clone(&reg);
        let j1_c = j1.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(20)).await;
            reg_c.cancel(&[j1_c], true);
        });

        let resp = reg.wait(&[j1], true, Some(5), true).await;
        assert!(!resp.timed_out);
        assert_eq!(resp.cancelled_count, 1);
        assert_eq!(resp.running_count, 0);
        tokio::time::sleep(Duration::from_millis(20)).await;
        assert!(dropped.load(Ordering::SeqCst), "cancelled task should drop");
    }
}
