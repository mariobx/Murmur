#![forbid(unsafe_code)]

use std::future::IntoFuture;
use std::sync::Arc;
use std::time::Duration;

use murmur_core::{AppConfig, TelemetryCollector, TelemetryStore};
use murmur_daemon::token::{AgentToken, local_key};
use murmur_daemon::{DaemonState, build_router, spawn_sampler_task};
use tokio::net::TcpListener;
use tokio::sync::watch;
use tracing::{info, warn};
use tracing_subscriber::EnvFilter;

const HELP: &str = "\
Runs the Murmur gateway, MCP server and telemetry service.

Usage: murmurd [OPTIONS]

Options:
  -h, --help     Print this help
  -V, --version  Print the version
  --agent-key    Print the key for agent control in a browser on this machine.
                 The desktop app finds it by itself.
  --new-agent-token
                 Create the token for agent control from other machines, replacing
                 any earlier one, and print it.

Settings are read from ~/.config/murmur/config.toml. MURMUR_HOST and MURMUR_PORT
override the listen address (default 127.0.0.1:11435).";

/// What to print instead of starting, if the arguments ask for it.
fn info_text(args: impl IntoIterator<Item = String>) -> Option<String> {
    args.into_iter().find_map(|arg| match arg.as_str() {
        "-h" | "--help" => Some(HELP.to_string()),
        "-V" | "--version" => Some(format!("murmurd {}", env!("CARGO_PKG_VERSION"))),
        _ => None,
    })
}

// Cap Tokio workers to 6 instead of spawning one per logical core (32+ on Strix Halo),
// preventing glibc multi-arena RSS proliferation while keeping async I/O throughput high.
#[tokio::main(worker_threads = 6)]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    if let Some(text) = info_text(std::env::args().skip(1)) {
        println!("{text}");
        return Ok(());
    }
    if std::env::args().skip(1).any(|arg| arg == "--new-agent-token") {
        println!("{}", AgentToken::create(&AgentToken::default_path())?);
        eprintln!("Keep this token safe. Murmur stores only a hash, so it can't be shown again.");
        return Ok(());
    }
    if std::env::args().skip(1).any(|arg| arg == "--agent-key") {
        println!("{}", local_key(&AppConfig::agent_key_path())?);
        return Ok(());
    }

    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info"));
    tracing_subscriber::fmt().with_env_filter(filter).init();

    let config_path = AppConfig::default_config_path();
    let config = AppConfig::load_or_default(Some(&config_path))?;
    let collector = TelemetryCollector::new();
    let profile = collector.host_profile().clone();
    let wake_mode = config.effective_wake_lock_mode(profile.is_laptop);

    let mut store = TelemetryStore::open(&config.storage.db_path)?;
    if config.storage.benchmarks_path.is_file() {
        let existing_count = store.list_benchmarks().map(|v| v.len()).unwrap_or(0);
        if existing_count == 0 {
            match store.import_benchmarks_json(&config.storage.benchmarks_path) {
                Ok(n) => info!(
                    count = n,
                    path = %config.storage.benchmarks_path.display(),
                    "imported existing benchmarks JSON into SQLite store"
                ),
                Err(err) => warn!(
                    error = %err,
                    path = %config.storage.benchmarks_path.display(),
                    "failed to import benchmarks JSON; continuing"
                ),
            }
        }
    }

    let bind_addr = format!("{}:{}", config.host, config.port);
    let listener = TcpListener::bind(&bind_addr).await?;

    let mut state = DaemonState::new(config.clone(), store, collector)
        .with_config_path(config_path)
        .with_agent_token(AgentToken::load(&AgentToken::default_path()));
    match local_key(&AppConfig::agent_key_path()) {
        Ok(key) => state = state.with_local_key(&key),
        Err(error) => warn!(%error, "no local key; agent control needs a token on this machine too"),
    }
    let state = Arc::new(state);
    let (shutdown_tx, shutdown_rx) = watch::channel(false);
    let sampler_handle = spawn_sampler_task(Arc::clone(&state), shutdown_rx.clone()).await;
    let task_runner_handle =
        murmur_daemon::task_runner::spawn_task_runner_task(Arc::clone(&state), shutdown_rx);

    info!(
        listen = %bind_addr,
        hostname = %profile.hostname,
        is_laptop = profile.is_laptop,
        wake_lock = %wake_mode,
        unsloth_url = %config.backends.unsloth_url,
        llama_server_url = %config.backends.llama_server_url,
        strata_url = %config.backends.strata_url,
        ollama_url = %config.backends.ollama_url,
        "murmurd listening"
    );

    let app = build_router(Arc::clone(&state));
    let mut server_shutdown_rx = shutdown_tx.subscribe();
    let server = axum::serve(
        listener,
        app.into_make_service_with_connect_info::<std::net::SocketAddr>(),
    )
    .with_graceful_shutdown(async move {
        let _ = server_shutdown_rx.changed().await;
    })
    .into_future();
    tokio::pin!(server);

    tokio::select! {
        res = &mut server => {
            res?;
        }
        () = shutdown_signal() => {
            info!("shutting down murmurd");
            state.agents.stop_all().await;
            let _ = shutdown_tx.send(true);
            if tokio::time::timeout(Duration::from_secs(3), &mut server).await.is_err() {
                warn!("HTTP drain timed out after 3s (stale keep-alive sockets); exiting cleanly");
            }
        }
    }

    let _ = shutdown_tx.send(true);
    let _ = sampler_handle.await;
    let _ = task_runner_handle.await;
    state.wake_lock.shutdown().await;
    Ok(())
}

async fn shutdown_signal() {
    #[cfg(unix)]
    let terminate = async {
        if let Ok(mut sig) =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
        {
            sig.recv().await;
        } else {
            std::future::pending::<()>().await;
        }
    };

    #[cfg(windows)]
    let terminate = async {
        use tokio::signal::windows;
        // GUI launches can have no attached console. Registration failures
        // must not turn into an immediate shutdown.
        tokio::select! {
            Some(()) = async { windows::ctrl_break().ok()?.recv().await } => {}
            Some(()) = async { windows::ctrl_close().ok()?.recv().await } => {}
            Some(()) = async { windows::ctrl_logoff().ok()?.recv().await } => {}
            Some(()) = async { windows::ctrl_shutdown().ok()?.recv().await } => {}
            else => std::future::pending::<()>().await,
        }
    };

    #[cfg(not(any(unix, windows)))]
    let terminate = std::future::pending::<()>();

    tokio::select! {
        Ok(()) = tokio::signal::ctrl_c() => {}
        () = terminate => {}
    }
}

#[cfg(test)]
mod tests {
    use super::info_text;

    #[test]
    fn help_and_version_print_instead_of_starting() {
        let ask = |arg: &str| info_text([arg.to_string()]);
        for arg in ["-h", "--help"] {
            assert!(ask(arg).unwrap().contains("Usage: murmurd"));
        }
        for arg in ["-V", "--version"] {
            assert_eq!(ask(arg).unwrap(), format!("murmurd {}", env!("CARGO_PKG_VERSION")));
        }
        assert_eq!(info_text([]), None);
        assert_eq!(ask("--other"), None);
    }
}
