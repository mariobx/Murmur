#![forbid(unsafe_code)]
#![cfg_attr(windows, windows_subsystem = "windows")]

#[cfg(windows)]
mod windows_process;

/// Keep one copy of the GUI and preserve terminal output from murmur.exe.
/// The desktop shortcut forwards its arguments directly, without a shell.
fn main() -> std::io::Result<()> {
    let app = std::env::current_exe()?
        .with_file_name(format!("murmur{}", std::env::consts::EXE_SUFFIX));
    let mut command = std::process::Command::new(app);
    #[cfg(windows)]
    windows_process::hide_console(&mut command);
    command.args(std::env::args_os().skip(1)).spawn().map(|_| ())
}
