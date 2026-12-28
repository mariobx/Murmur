#![forbid(unsafe_code)]

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use murmur_core::{WakeLockMode, WakeLockStatus};
use tokio::sync::Mutex;

#[cfg(target_os = "linux")]
const INHIBITOR_WHAT: &str = "sleep:idle:handle-lid-switch";
const INHIBITOR_WHO: &str = "Murmur";
#[cfg(target_os = "linux")]
const INHIBITOR_WHY: &str = "Active Local Neural Inference & Router";
#[cfg(target_os = "linux")]
const INHIBITOR_MODE: &str = "block";
const RETRY_BACKOFF: Duration = Duration::from_secs(30);

type InhibitorToken = Box<dyn Send + Sync>;
type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

trait InhibitorBackend: Send + Sync {
    fn acquire(&self) -> BoxFuture<'_, Result<InhibitorToken, String>>;
}

#[cfg(target_os = "linux")]
#[zbus::proxy(
    interface = "org.freedesktop.login1.Manager",
    default_service = "org.freedesktop.login1",
    default_path = "/org/freedesktop/login1"
)]
trait Login1Manager {
    fn inhibit(
        &self,
        what: &str,
        who: &str,
        why: &str,
        mode: &str,
    ) -> zbus::Result<zbus::OwnedFd>;
}

#[cfg(target_os = "linux")]
struct Login1Backend {
    connection: Mutex<Option<zbus::Connection>>,
}

#[cfg(target_os = "linux")]
impl Login1Backend {
    fn new() -> Self {
        Self {
            connection: Mutex::new(None),
        }
    }

    async fn acquire_inner(&self) -> Result<InhibitorToken, String> {
        let mut conn_slot = self.connection.lock().await;
        let conn = if let Some(existing) = conn_slot.as_ref() {
            existing.clone()
        } else {
            let fresh = zbus::Connection::system()
                .await
                .map_err(|err| format!("system D-Bus unavailable: {err}"))?;
            *conn_slot = Some(fresh.clone());
            fresh
        };

        let proxy = match Login1ManagerProxy::new(&conn).await {
            Ok(p) => p,
            Err(err) => {
                *conn_slot = None;
                return Err(format!("login1 proxy init failed: {err}"));
            }
        };

        match proxy
            .inhibit(INHIBITOR_WHAT, INHIBITOR_WHO, INHIBITOR_WHY, INHIBITOR_MODE)
            .await
        {
            Ok(fd) => Ok(Box::new(fd)),
            Err(err) => {
                *conn_slot = None;
                Err(format!("login1 inhibit denied: {err}"))
            }
        }
    }
}

#[cfg(target_os = "linux")]
impl InhibitorBackend for Login1Backend {
    fn acquire(&self) -> BoxFuture<'_, Result<InhibitorToken, String>> {
        Box::pin(self.acquire_inner())
    }
}

#[cfg(not(target_os = "linux"))]
struct UnsupportedBackend;

#[cfg(not(target_os = "linux"))]
impl InhibitorBackend for UnsupportedBackend {
    fn acquire(&self) -> BoxFuture<'_, Result<InhibitorToken, String>> {
        Box::pin(async { Err("Wake locks currently require Linux with systemd-logind.".into()) })
    }
}

struct State {
    mode: WakeLockMode,
    active_token: Option<InhibitorToken>,
    last_error: Option<String>,
    last_attempt: Option<Instant>,
}

struct Inner {
    backend: Arc<dyn InhibitorBackend>,
    active_inference: AtomicUsize,
    state: Mutex<State>,
}

impl Inner {
    fn want_active(&self, mode: WakeLockMode) -> bool {
        match mode {
            WakeLockMode::Always => true,
            WakeLockMode::OnInference => self.active_inference.load(Ordering::Acquire) > 0,
            WakeLockMode::Off => false,
        }
    }

    async fn sync_locked(&self, state: &mut State, force_retry: bool) {
        let want = self.want_active(state.mode);
        if want {
            if state.active_token.is_some() {
                return;
            }
            if !force_retry
                && state.last_error.is_some()
                && state
                    .last_attempt
                    .is_some_and(|t| t.elapsed() < RETRY_BACKOFF)
            {
                return;
            }
            state.last_attempt = Some(Instant::now());
            match self.backend.acquire().await {
                Ok(token) => {
                    tracing::info!(
                        who = INHIBITOR_WHO,
                        mode = %state.mode,
                        "acquired systemd-logind wake-lock"
                    );
                    state.active_token = Some(token);
                    state.last_error = None;
                }
                Err(err) => {
                    tracing::warn!(
                        who = INHIBITOR_WHO,
                        mode = %state.mode,
                        error = %err,
                        "failed to acquire wake-lock"
                    );
                    state.last_error = Some(err);
                }
            }
        } else if state.active_token.take().is_some() {
            tracing::info!(
                who = INHIBITOR_WHO,
                mode = %state.mode,
                "released systemd-logind wake-lock"
            );
        }
    }
}

pub struct InferenceGuard {
    inner: Arc<Inner>,
}

impl Drop for InferenceGuard {
    fn drop(&mut self) {
        let prev = self.inner.active_inference.fetch_sub(1, Ordering::AcqRel);
        if prev != 1 {
            return;
        }
        if let Ok(mut state) = self.inner.state.try_lock() {
            if state.mode == WakeLockMode::OnInference
                && self.inner.active_inference.load(Ordering::Acquire) == 0
                && state.active_token.take().is_some()
            {
                tracing::info!(
                    who = INHIBITOR_WHO,
                    "released on-inference systemd-logind wake-lock"
                );
            }
            return;
        }
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            let inner = Arc::clone(&self.inner);
            handle.spawn(async move {
                let mut state = inner.state.lock().await;
                if state.mode == WakeLockMode::OnInference
                    && inner.active_inference.load(Ordering::Acquire) == 0
                    && state.active_token.take().is_some()
                {
                    tracing::info!(
                        who = INHIBITOR_WHO,
                        "released on-inference systemd-logind wake-lock"
                    );
                }
            });
        }
    }
}

#[derive(Clone)]
pub struct WakeLockManager {
    inner: Arc<Inner>,
}

impl WakeLockManager {
    pub fn new(mode: WakeLockMode) -> Self {
        #[cfg(target_os = "linux")]
        let backend = Login1Backend::new();
        #[cfg(not(target_os = "linux"))]
        let backend = UnsupportedBackend;
        Self::with_backend(mode, Arc::new(backend))
    }

    fn with_backend(mode: WakeLockMode, backend: Arc<dyn InhibitorBackend>) -> Self {
        let mgr = Self {
            inner: Arc::new(Inner {
                backend,
                active_inference: AtomicUsize::new(0),
                state: Mutex::new(State {
                    mode,
                    active_token: None,
                    last_error: None,
                    last_attempt: None,
                }),
            }),
        };
        if mode == WakeLockMode::Always
            && let Ok(handle) = tokio::runtime::Handle::try_current()
        {
            let cloned = mgr.clone();
            handle.spawn(async move {
                let mut state = cloned.inner.state.lock().await;
                cloned.inner.sync_locked(&mut state, true).await;
            });
        }
        mgr
    }

    pub async fn set_mode(&self, mode: WakeLockMode) {
        let mut state = self.inner.state.lock().await;
        state.mode = mode;
        if mode == WakeLockMode::Off {
            state.last_error = None;
            state.last_attempt = None;
        }
        self.inner.sync_locked(&mut state, true).await;
    }

    pub async fn acquire_inference(&self) -> InferenceGuard {
        let prev = self.inner.active_inference.fetch_add(1, Ordering::AcqRel);
        let mut state = self.inner.state.lock().await;
        self.inner.sync_locked(&mut state, prev == 0).await;
        InferenceGuard {
            inner: Arc::clone(&self.inner),
        }
    }

    pub async fn status(&self) -> WakeLockStatus {
        let mut state = self.inner.state.lock().await;
        self.inner.sync_locked(&mut state, false).await;
        WakeLockStatus {
            mode: state.mode,
            active: state.active_token.is_some(),
            inhibitor_who: INHIBITOR_WHO.to_string(),
            error: state.last_error.clone(),
        }
    }

    pub async fn shutdown(&self) {
        let mut state = self.inner.state.lock().await;
        state.mode = WakeLockMode::Off;
        state.last_error = None;
        state.last_attempt = None;
        if state.active_token.take().is_some() {
            tracing::info!(who = INHIBITOR_WHO, "released wake-lock on shutdown");
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex as StdMutex;

    use super::*;

    #[cfg(not(target_os = "linux"))]
    #[tokio::test]
    async fn unsupported_wake_locks_are_never_reported_as_active() {
        let manager = WakeLockManager::new(WakeLockMode::Off);
        assert!(manager.status().await.error.is_none());
        manager.set_mode(WakeLockMode::Always).await;
        let status = manager.status().await;
        assert!(!status.active);
        assert!(status.error.unwrap().contains("Linux"));
        manager.set_mode(WakeLockMode::Off).await;
        assert!(manager.status().await.error.is_none());
    }

    struct MockToken {
        held: Arc<AtomicUsize>,
        released: Arc<AtomicUsize>,
    }

    impl Drop for MockToken {
        fn drop(&mut self) {
            self.held.fetch_sub(1, Ordering::AcqRel);
            self.released.fetch_add(1, Ordering::AcqRel);
        }
    }

    struct MockBackend {
        held: Arc<AtomicUsize>,
        acquired: Arc<AtomicUsize>,
        released: Arc<AtomicUsize>,
        next_error: StdMutex<Option<String>>,
    }

    impl MockBackend {
        fn new() -> Arc<Self> {
            Arc::new(Self {
                held: Arc::new(AtomicUsize::new(0)),
                acquired: Arc::new(AtomicUsize::new(0)),
                released: Arc::new(AtomicUsize::new(0)),
                next_error: StdMutex::new(None),
            })
        }

        fn set_error(&self, err: Option<&str>) {
            *self.next_error.lock().unwrap() = err.map(ToString::to_string);
        }

        fn held(&self) -> usize {
            self.held.load(Ordering::Acquire)
        }

        fn acquired(&self) -> usize {
            self.acquired.load(Ordering::Acquire)
        }

        fn released(&self) -> usize {
            self.released.load(Ordering::Acquire)
        }
    }

    impl InhibitorBackend for MockBackend {
        fn acquire(&self) -> BoxFuture<'_, Result<InhibitorToken, String>> {
            let err = self.next_error.lock().unwrap().clone();
            let held = Arc::clone(&self.held);
            let acquired = Arc::clone(&self.acquired);
            let released = Arc::clone(&self.released);
            Box::pin(async move {
                if let Some(msg) = err {
                    return Err(msg);
                }
                held.fetch_add(1, Ordering::AcqRel);
                acquired.fetch_add(1, Ordering::AcqRel);
                Ok(Box::new(MockToken { held, released }) as InhibitorToken)
            })
        }
    }

    #[tokio::test]
    async fn always_mode_acquires_immediately_and_deduplicates() {
        let backend = MockBackend::new();
        let mgr = WakeLockManager::with_backend(WakeLockMode::Always, backend.clone());

        let status = mgr.status().await;
        assert_eq!(status.mode, WakeLockMode::Always);
        assert!(status.active);
        assert_eq!(status.inhibitor_who, "Murmur");
        assert!(status.error.is_none());
        assert_eq!(backend.acquired(), 1);
        assert_eq!(backend.held(), 1);

        let guard = mgr.acquire_inference().await;
        assert_eq!(backend.acquired(), 1);
        drop(guard);
        let status_after = mgr.status().await;
        assert!(status_after.active);
        assert_eq!(backend.held(), 1);
        assert_eq!(backend.released(), 0);
    }

    #[tokio::test]
    async fn on_inference_refcount_transitions() {
        let backend = MockBackend::new();
        let mgr = WakeLockManager::with_backend(WakeLockMode::OnInference, backend.clone());

        let s0 = mgr.status().await;
        assert_eq!(s0.mode, WakeLockMode::OnInference);
        assert!(!s0.active);
        assert_eq!(backend.held(), 0);

        let g1 = mgr.acquire_inference().await;
        assert_eq!(backend.acquired(), 1);
        assert_eq!(backend.held(), 1);
        assert!(mgr.status().await.active);

        let g2 = mgr.acquire_inference().await;
        assert_eq!(backend.acquired(), 1);
        assert_eq!(backend.held(), 1);

        drop(g1);
        assert_eq!(backend.held(), 1);
        assert_eq!(backend.released(), 0);
        assert!(mgr.status().await.active);

        drop(g2);
        assert_eq!(backend.held(), 0);
        assert_eq!(backend.released(), 1);
        assert!(!mgr.status().await.active);
    }

    #[tokio::test]
    async fn off_mode_and_set_mode_transitions() {
        let backend = MockBackend::new();
        let mgr = WakeLockManager::with_backend(WakeLockMode::Off, backend.clone());

        let g = mgr.acquire_inference().await;
        assert!(!mgr.status().await.active);
        assert_eq!(backend.acquired(), 0);

        mgr.set_mode(WakeLockMode::OnInference).await;
        assert!(mgr.status().await.active);
        assert_eq!(backend.acquired(), 1);

        mgr.set_mode(WakeLockMode::Always).await;
        assert!(mgr.status().await.active);
        assert_eq!(backend.acquired(), 1);

        drop(g);
        assert!(mgr.status().await.active);
        assert_eq!(backend.released(), 0);

        mgr.set_mode(WakeLockMode::Off).await;
        let status = mgr.status().await;
        assert_eq!(status.mode, WakeLockMode::Off);
        assert!(!status.active);
        assert_eq!(backend.held(), 0);
        assert_eq!(backend.released(), 1);
    }

    #[tokio::test]
    async fn shutdown_sets_off_and_releases_fd() {
        let backend = MockBackend::new();
        let mgr = WakeLockManager::with_backend(WakeLockMode::Always, backend.clone());
        assert!(mgr.status().await.active);

        mgr.shutdown().await;
        let status = mgr.status().await;
        assert_eq!(status.mode, WakeLockMode::Off);
        assert!(!status.active);
        assert!(status.error.is_none());
        assert_eq!(backend.held(), 0);
        assert_eq!(backend.released(), 1);
    }

    #[tokio::test]
    async fn dbus_failure_recorded_without_panic_and_clears_on_recovery() {
        let backend = MockBackend::new();
        backend.set_error(Some("system D-Bus unavailable: denied"));
        let mgr = WakeLockManager::with_backend(WakeLockMode::Always, backend.clone());

        let s1 = mgr.status().await;
        assert!(!s1.active);
        assert_eq!(s1.error.as_deref(), Some("system D-Bus unavailable: denied"));
        let calls_after_first = backend.acquired();
        assert_eq!(calls_after_first, 0);

        // Second status poll stays within backoff and preserves error.
        let s2 = mgr.status().await;
        assert!(!s2.active);
        assert_eq!(s2.error.as_deref(), Some("system D-Bus unavailable: denied"));

        // Explicit mode switch retries immediately and clears error on success.
        backend.set_error(None);
        mgr.set_mode(WakeLockMode::Always).await;
        let s3 = mgr.status().await;
        assert!(s3.active);
        assert!(s3.error.is_none());
        assert_eq!(backend.held(), 1);

        // Off clears any error.
        backend.set_error(Some("temporary error"));
        mgr.set_mode(WakeLockMode::Off).await;
        let s4 = mgr.status().await;
        assert!(!s4.active);
        assert!(s4.error.is_none());
    }
}
