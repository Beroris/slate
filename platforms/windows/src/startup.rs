//! "Start Slate when I sign in": a value in the user's Run key, the same one the installer's
//! option writes, so the two agree. Slate starts minimized then, ready on the taskbar.

use crate::util::wide;
use windows::Win32::System::Registry::{HKEY_CURRENT_USER, REG_SZ, RegDeleteKeyValueW, RegSetKeyValueW};
use windows::core::PCWSTR;

const RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
const VALUE: &str = "Slate";
/// Passed by the Run key, so Slate starts on the taskbar rather than in the way.
pub const MINIMIZED_ARG: &str = "--minimized";

/// Whether Windows starts this copy of Slate at sign-in.
pub fn enabled() -> bool {
    let Some(command) = crate::update::read_string(RUN_KEY, VALUE) else { return false };
    let Ok(exe) = std::env::current_exe() else { return false };
    command.to_lowercase().contains(&exe.to_string_lossy().to_lowercase())
}

/// Turns starting at sign-in on or off, for this copy. Says whether Windows took it.
pub fn set(on: bool) -> bool {
    let (key, value) = (wide(RUN_KEY), wide(VALUE));
    unsafe {
        if on {
            let Ok(exe) = std::env::current_exe() else { return false };
            let command = wide(&format!("\"{}\" {MINIMIZED_ARG}", exe.display()));
            RegSetKeyValueW(HKEY_CURRENT_USER, PCWSTR(key.as_ptr()), PCWSTR(value.as_ptr()), REG_SZ.0, Some(command.as_ptr() as *const _), (command.len() * 2) as u32).is_ok()
        } else {
            let status = RegDeleteKeyValueW(HKEY_CURRENT_USER, PCWSTR(key.as_ptr()), PCWSTR(value.as_ptr()));
            status.is_ok() || status == windows::Win32::Foundation::ERROR_FILE_NOT_FOUND
        }
    }
}
