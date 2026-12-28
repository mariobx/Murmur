#![forbid(unsafe_code)]

#[cfg(windows)]
mod windows_process;

use std::fs::OpenOptions;
use std::net::{SocketAddr, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use murmur_core::AppConfig;
use murmur_gui::cli::{parse_cli, run_cli};
use murmur_gui::{MurmurApp, decode_murmur_logo_rgba};
use rust_glass::{Options, WindowIcon, run};

struct AutoDaemonGuard(Option<Child>);

impl Drop for AutoDaemonGuard {
    fn drop(&mut self) {
        if let Some(mut child) = self.0.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

fn is_local_daemon_listening(port: u16) -> bool {
    let addr = SocketAddr::from(([127, 0, 0, 1], port));
    TcpStream::connect_timeout(&addr, Duration::from_millis(140)).is_ok()
}

fn daemon_binary(exe: Option<&Path>) -> PathBuf {
    let name = if cfg!(windows) { "murmurd.exe" } else { "murmurd" };
    // The packaged executables live together, including under Contents/MacOS.
    // Keep PATH fallback for users who installed the daemon separately.
    exe.and_then(Path::parent)
        .map(|dir| dir.join(name))
        .filter(|path| path.is_file())
        .unwrap_or_else(|| PathBuf::from(name))
}

#[cfg(any(target_os = "macos", test))]
fn macos_daemon_path(
    inherited: Option<&std::ffi::OsStr>,
    home: Option<&Path>,
) -> Result<std::ffi::OsString, std::env::JoinPathsError> {
    // Finder launches do not run the user's shell startup files. Extend only
    // the child PATH so that installed adapters and their interpreters resolve.
    let mut dirs: Vec<_> = inherited
        .into_iter()
        .flat_map(std::env::split_paths)
        .filter(|dir| !dir.as_os_str().is_empty())
        .collect();
    let mut append = |dir: PathBuf| {
        if !dirs.contains(&dir) {
            dirs.push(dir);
        }
    };
    for path in ["/usr/bin", "/bin", "/usr/sbin", "/sbin", "/opt/homebrew/bin", "/usr/local/bin"] {
        append(path.into());
    }
    if let Some(home) = home.filter(|dir| dir.is_absolute()) {
        for path in [".local/bin", ".cargo/bin", ".npm-global/bin"] {
            append(home.join(path));
        }
    }
    std::env::join_paths(dirs)
}

/// Returns `true` on Linux when systemd user service `murmurd.service` is active or starting.
/// Prevents the GUI from racing systemd during `systemctl --user restart murmurd.service` and
/// spawning an unmanaged duplicate daemon that causes `AddrInUse` crash loops.
fn is_systemd_murmurd_managed() -> bool {
    #[cfg(target_os = "linux")]
    {
        if let Ok(output) = Command::new("systemctl")
            .args(["--user", "is-active", "murmurd.service"])
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .output()
        {
            let state = String::from_utf8_lossy(&output.stdout);
            let trimmed = state.trim();
            return matches!(trimmed, "active" | "activating" | "reloading");
        }
    }
    false
}

/// Ensures a local `murmurd` daemon is reachable before opening the GUI window.
/// If a daemon is already running or managed by systemd, waits briefly and never spawns a competing
/// child process. Otherwise spawns sibling `murmurd` and stops it cleanly on GUI exit.
fn ensure_local_daemon(cfg: &AppConfig) -> AutoDaemonGuard {
    if is_local_daemon_listening(cfg.port) {
        return AutoDaemonGuard(None);
    }

    if is_systemd_murmurd_managed() {
        tracing::info!(
            port = cfg.port,
            "murmurd.service is managed by systemd; waiting for it instead of spawning a duplicate daemon"
        );
        let deadline = Instant::now() + Duration::from_millis(2500);
        while Instant::now() < deadline {
            if is_local_daemon_listening(cfg.port) {
                break;
            }
            std::thread::sleep(Duration::from_millis(80));
        }
        return AutoDaemonGuard(None);
    }

    let bin = daemon_binary(std::env::current_exe().ok().as_deref());
    let log_dir = cfg
        .storage
        .db_path
        .parent()
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."));
    let _ = std::fs::create_dir_all(&log_dir);
    let log_path = log_dir.join("murmurd.log");

    let stdout_cfg = OpenOptions::new()
        .create(true)
        .append(true)
        .open(&log_path)
        .map(Stdio::from)
        .unwrap_or_else(|_| Stdio::null());
    let stderr_cfg = OpenOptions::new()
        .create(true)
        .append(true)
        .open(&log_path)
        .map(Stdio::from)
        .unwrap_or_else(|_| Stdio::null());

    let mut command = Command::new(&bin);
    #[cfg(windows)]
    windows_process::hide_console(&mut command);
    #[cfg(target_os = "macos")]
    if let Ok(path) = macos_daemon_path(
        std::env::var_os("PATH").as_deref(),
        std::env::var_os("HOME").as_deref().map(Path::new),
    ) {
        command.env("PATH", path);
    }
    match command
        .stdin(Stdio::null())
        .stdout(stdout_cfg)
        .stderr(stderr_cfg)
        .spawn()
    {
        Ok(child) => {
            tracing::info!(
                daemon = %bin.display(),
                port = cfg.port,
                log = %log_path.display(),
                "auto-started murmurd background daemon"
            );
            let deadline = Instant::now() + Duration::from_millis(1500);
            while Instant::now() < deadline {
                if is_local_daemon_listening(cfg.port) {
                    break;
                }
                std::thread::sleep(Duration::from_millis(60));
            }
            AutoDaemonGuard(Some(child))
        }
        Err(err) => {
            tracing::warn!(
                daemon = %bin.display(),
                error = %err,
                "could not auto-start murmurd; GUI will retry connecting automatically"
            );
            AutoDaemonGuard(None)
        }
    }
}

fn main() -> Result<(), String> {
    let args: Vec<String> = std::env::args().collect();
    if matches!(args.as_slice(), [_, arg] if arg == "--version" || arg == "-V") {
        println!("murmur {}", env!("CARGO_PKG_VERSION"));
        return Ok(());
    }
    if let Some(cli_result) = parse_cli(&args[1..]) {
        let cli_args = cli_result?;
        let default_url = AppConfig::load_or_default(None)
            .map(|c| format!("http://127.0.0.1:{}", c.port))
            .unwrap_or_else(|_| murmur_gui::cli::DEFAULT_DAEMON_URL.to_string());
        if let Err(err) = run_cli(cli_args, &default_url) {
            eprintln!("error: {err}");
            std::process::exit(1);
        }
        return Ok(());
    }

    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .init();

    let cfg = match AppConfig::load_or_default(None) {
        Ok(cfg) => cfg,
        Err(err) => {
            tracing::warn!("Failed to load config, falling back to defaults: {err}");
            AppConfig::default()
        }
    };

    let mut no_autostart = false;
    for arg in &args[1..] {
        if arg == "--no-autostart" {
            no_autostart = true;
        }
    }

    let _daemon_guard = if no_autostart {
        AutoDaemonGuard(None)
    } else {
        ensure_local_daemon(&cfg)
    };

    let mut app = MurmurApp::new(cfg);
    let mut i = 1;
    while i < args.len() {
        let arg = args[i].as_str();
        let tab_val = if let Some(rest) = arg.strip_prefix("--tab=") {
            Some(rest)
        } else if arg == "--tab" && i + 1 < args.len() {
            i += 1;
            Some(args[i].as_str())
        } else {
            None
        };
        if let Some(tab) = tab_val {
            match tab.trim().to_ascii_lowercase().as_str() {
                "slots" | "0" => app.set_tab(0),
                "swarm" | "murmur" | "swarm-view" | "peek" | "1" => app.set_tab(1),
                "performance" | "perf" | "2" => app.set_tab(2),
                "models" | "settings" | "3" => app.set_tab(3),
                "providers" | "connectors" | "vendors" | "benchmarks" | "bench" | "4" => {
                    app.set_tab(4)
                }
                "traces" | "5" => app.set_tab(5),
                _ => {}
            }
        }
        i += 1;
    }

    let icon = decode_murmur_logo_rgba().map(|(width, height, rgba)| WindowIcon {
        width,
        height,
        rgba,
    });

    let options = Options {
        title: "Murmur".into(),
        size: (1280.0, 820.0),
        min_size: (960.0, 640.0),
        icon,
        ..Default::default()
    };

    run(options, app)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn packaged_daemon_resolves_beside_executable_with_spaces() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("Test install/Murmur.app/Contents/MacOS");
        std::fs::create_dir_all(&dir).unwrap();
        let exe = dir.join(format!("murmur{}", std::env::consts::EXE_SUFFIX));
        let name = format!("murmurd{}", std::env::consts::EXE_SUFFIX);
        let sibling = dir.join(&name);
        assert_eq!(daemon_binary(None), PathBuf::from(&name));
        assert_eq!(daemon_binary(Some(&exe)), PathBuf::from(&name));
        std::fs::write(&sibling, b"fixture").unwrap();
        assert_eq!(daemon_binary(Some(&exe)), sibling);
    }

    #[test]
    fn finder_path_preserves_user_precedence_and_adds_cli_locations_once() {
        let root = tempfile::tempdir().unwrap();
        let home = root.path().join("Demo User");
        let first = home.join("tools");
        let brew = Path::new("/opt/homebrew/bin");
        let inherited = std::env::join_paths([first.as_path(), brew]).unwrap();
        let path = macos_daemon_path(Some(&inherited), Some(&home)).unwrap();
        let dirs: Vec<_> = std::env::split_paths(&path).collect();
        assert_eq!(dirs[0], first);
        assert_eq!(dirs.iter().filter(|dir| dir.as_path() == brew).count(), 1);
        assert!(dirs.contains(&home.join(".cargo/bin")));
        let fallback = macos_daemon_path(None, None).unwrap();
        assert!(std::env::split_paths(&fallback).any(|dir| dir == Path::new("/usr/local/bin")));
    }
}
