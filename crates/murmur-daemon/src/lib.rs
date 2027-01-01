#![forbid(unsafe_code)]

pub mod agents;
pub mod api;
pub mod backends;
pub mod benchmark;
mod browser_guard;
pub mod cli_bridge;
pub mod google_auth;
pub mod harness_connect;
pub mod hooks;
pub mod mcp;
pub mod onboarding;
pub mod orchestrator;
pub mod otlp;
pub mod router;
pub mod sdk_bridge;
pub mod state;
pub mod task_runner;
mod thisbe;
pub mod token;
pub mod wakelock;
#[cfg(feature = "web-ui")]
mod web_ui;

use std::sync::Arc;

use axum::Router;
use axum::routing::{get, post};

pub use state::{DaemonState, spawn_sampler_task};

pub fn build_router(state: Arc<DaemonState>) -> Router {
    let policy = Arc::new(browser_guard::BrowserPolicy::new(&state.config.allowed_origins));
    let router = Router::new();
    #[cfg(feature = "web-ui")]
    let router = if state.config.web_ui {
        router.merge(web_ui::router())
    } else {
        router
    };
    router
        .route("/mcp", get(mcp::mcp_get_handler).post(mcp::mcp_post_handler))
        .route("/api/v1/hooks/antigravity", post(hooks::antigravity_endpoint))
        .route("/api/v1/hooks/claude-code", post(hooks::claude_code_hook))
        .route("/api/v1/hooks/kimi", post(hooks::kimi_hook))
        .route("/api/v1/hooks/codex", post(hooks::codex_endpoint))
        .route("/api/v1/hooks/cursor", post(hooks::cursor_hook))
        .route("/api/v1/hooks/hermes", post(hooks::hermes_hook))
        .route("/api/v1/hooks/generic", post(hooks::generic_hook))
        .merge(router::router())
        .merge(api::router())
        .merge(agents::control::router(&state))
        .layer(browser_guard::cors_layer(Arc::clone(&policy)))
        // Added last so it runs first, ahead of CORS and every handler.
        .layer(axum::middleware::from_fn_with_state(policy, browser_guard::guard))
        .with_state(state)
}
