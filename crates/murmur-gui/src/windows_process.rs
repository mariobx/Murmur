//! Both the desktop shortcut and its daemon start without a new console window.
use std::os::windows::process::CommandExt;
use std::process::Command;

pub(crate) fn hide_console(command: &mut Command) {
    // Win32 Process Creation Flags (WinBase.h).
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    command.creation_flags(CREATE_NO_WINDOW);
}
