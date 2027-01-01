//! Small helpers shared by the windows.

use std::path::{Path, PathBuf};
use windows::Win32::Foundation::{HMODULE, HWND, LPARAM, WPARAM};
use windows::Win32::System::LibraryLoader::{LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW};
use windows::Win32::System::SystemInformation::GetSystemWindowsDirectoryW;
use windows::Win32::UI::Input::KeyboardAndMouse::{GetKeyState, TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent, VIRTUAL_KEY};
use windows::Win32::UI::WindowsAndMessaging::PostMessageW;
use windows::core::PCWSTR;

pub fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

pub fn scale(value: i32, dpi: u32) -> i32 {
    (value * dpi as i32 + 48) / 96
}

pub fn key_held(key: VIRTUAL_KEY) -> bool {
    unsafe { GetKeyState(key.0 as i32) < 0 }
}

pub const WM_MOUSELEAVE: u32 = 0x02A3;

/// Asks for WM_MOUSELEAVE, so hover marks go when the pointer does.
pub fn track_leave(hwnd: HWND) {
    let mut track = TRACKMOUSEEVENT { cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32, dwFlags: TME_LEAVE, hwndTrack: hwnd, dwHoverTime: 0 };
    unsafe {
        let _ = TrackMouseEvent(&mut track);
    }
}

pub fn loword(value: isize) -> i32 {
    (value & 0xFFFF) as i16 as i32
}

pub fn hiword(value: isize) -> i32 {
    ((value >> 16) & 0xFFFF) as i16 as i32
}

/// A window handle that can go to another thread, to post to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SendHwnd(pub isize);

unsafe impl Send for SendHwnd {}

impl SendHwnd {
    pub fn new(hwnd: HWND) -> SendHwnd {
        SendHwnd(hwnd.0 as isize)
    }

    pub fn hwnd(self) -> HWND {
        HWND(self.0 as *mut _)
    }

    pub fn post(self, message: u32, wparam: usize, lparam: isize) {
        unsafe {
            let _ = PostMessageW(Some(self.hwnd()), message, WPARAM(wparam), LPARAM(lparam));
        }
    }
}

/// Whether this copy runs portable: its file name says so, and it keeps everything beside itself.
pub fn is_portable() -> bool {
    std::env::current_exe()
        .ok()
        .and_then(|exe| exe.file_name().map(|n| n.to_string_lossy().to_ascii_lowercase()))
        .is_some_and(|name| name.contains("portable"))
}

/// Where settings, notes and backups live: `%APPDATA%\Slate`, or `Slate settings` beside a
/// portable copy. `SLATE_DATA_DIR` overrides both, for tests.
pub fn data_dir() -> PathBuf {
    if let Some(dir) = std::env::var_os("SLATE_DATA_DIR") {
        return PathBuf::from(dir);
    }
    if is_portable() {
        if let Some(dir) = std::env::current_exe().ok().and_then(|exe| exe.parent().map(Path::to_path_buf)) {
            return dir.join("Slate settings");
        }
    }
    std::env::var_os("APPDATA")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("USERPROFILE").map(|p| PathBuf::from(p).join("AppData\\Roaming")))
        .unwrap_or_else(std::env::temp_dir)
        .join("Slate")
}

/// Orbit's notes database, if Orbit has one on this PC. `SLATE_ORBIT_DB` points elsewhere, for tests.
pub fn orbit_database() -> Option<PathBuf> {
    let path = match std::env::var_os("SLATE_ORBIT_DB") {
        Some(path) => PathBuf::from(path),
        None => std::env::var_os("LOCALAPPDATA").map(PathBuf::from)?.join("Orbit").join("orbit.db"),
    };
    path.is_file().then_some(path)
}

/// Writes through a temporary file and renames it over the old one, so a crash leaves the old
/// content or the new, never half of it. The new content reaches the disk before the rename does.
pub fn write_atomic(path: &Path, content: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    let tmp = path.with_extension("tmp");
    let written = std::fs::File::create(&tmp).and_then(|mut file| {
        file.write_all(content)?;
        flush(&file)
    });
    let result = written.and_then(|()| std::fs::rename(&tmp, path));
    if result.is_err() {
        // Half a file is no use, and on a full disk it's in the way of everything else.
        let _ = std::fs::remove_file(&tmp);
    }
    result
}

/// What a backup holds once it's done with. An empty one means something else: that the owner
/// cleared the text.
const DISCARDED: &str = "\0";

/// Removes a backup. One that can't be removed is marked instead, so its text doesn't come back.
pub fn discard_backup(path: &Path) {
    if std::fs::remove_file(path).is_err() && path.exists() {
        let _ = std::fs::write(path, DISCARDED);
    }
}

/// A backup's text, unless it was discarded.
pub fn read_backup(path: &Path) -> Option<String> {
    let text = std::fs::read_to_string(path).ok()?;
    if text == DISCARDED {
        let _ = std::fs::remove_file(path);
        return None;
    }
    Some(text)
}

/// Loads one of Windows' own DLLs, from Windows' folder and nowhere else.
pub fn load_system(name: PCWSTR) -> windows::core::Result<HMODULE> {
    unsafe { LoadLibraryExW(name, None, LOAD_LIBRARY_SEARCH_SYSTEM32) }
}

/// The whole path of File Explorer.
pub fn explorer() -> String {
    let mut folder = [0u16; 260];
    let length = unsafe { GetSystemWindowsDirectoryW(Some(&mut folder)) } as usize;
    format!(r"{}\explorer.exe", String::from_utf16_lossy(&folder[..length.min(folder.len())]))
}

/// Waits until a file's content is on the disk. Some network and virtual drives have no way to
/// ask for that, which is no reason not to save there.
pub fn flush(file: &std::fs::File) -> std::io::Result<()> {
    const INVALID_FUNCTION: i32 = 1;
    const NOT_SUPPORTED: i32 = 50;
    match file.sync_all() {
        Err(error) if matches!(error.raw_os_error(), Some(INVALID_FUNCTION | NOT_SUPPORTED)) => Ok(()),
        result => result,
    }
}

/// A full path as people write it, without the prefix Windows puts in front.
pub fn plain_path(path: &str) -> String {
    match path.strip_prefix(r"\\?\UNC\") {
        Some(share) => format!(r"\\{share}"),
        None => path.strip_prefix(r"\\?\").unwrap_or(path).to_string(),
    }
}

pub fn file_name(path: &str) -> String {
    Path::new(path).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| path.to_string())
}

/// With `SLATE_TRACE` set, writes timings to `trace.log` in the data folder, for measuring.
pub fn trace(line: &str) {
    if std::env::var_os("SLATE_TRACE").is_none() {
        return;
    }
    use std::io::Write;
    if let Ok(mut file) = std::fs::OpenOptions::new().create(true).append(true).open(data_dir().join("trace.log")) {
        let _ = writeln!(file, "{line}");
    }
}

/// Writes how long something took, with `SLATE_TRACE` set.
pub fn trace_since(what: &str, started: std::time::Instant) {
    trace(&format!("{what} in {:.2} ms", started.elapsed().as_secs_f64() * 1000.0));
}

/// Microseconds since the process started, from Windows' record of when it did.
pub fn since_process_start() -> Option<f64> {
    use windows::Win32::Foundation::FILETIME;
    use windows::Win32::System::Threading::{GetCurrentProcess, GetProcessTimes};
    let (mut created, mut exit, mut kernel, mut user) = (FILETIME::default(), FILETIME::default(), FILETIME::default(), FILETIME::default());
    unsafe { GetProcessTimes(GetCurrentProcess(), &mut created, &mut exit, &mut kernel, &mut user).ok()? };
    let now = unsafe { windows::Win32::System::SystemInformation::GetSystemTimePreciseAsFileTime() };
    let ticks = |t: FILETIME| ((t.dwHighDateTime as u64) << 32) | t.dwLowDateTime as u64;
    Some(ticks(now).saturating_sub(ticks(created)) as f64 / 10.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn full_paths_read_as_people_write_them() {
        assert_eq!(plain_path(r"\\?\C:\notes\a.txt"), r"C:\notes\a.txt");
        assert_eq!(plain_path(r"\\?\UNC\nas\share\a.txt"), r"\\nas\share\a.txt");
        assert_eq!(plain_path(r"\\nas\share\a.txt"), r"\\nas\share\a.txt");
    }

    #[test]
    fn a_backup_that_cant_be_deleted_doesnt_come_back() {
        use std::os::windows::fs::OpenOptionsExt;
        let path = std::env::temp_dir().join(format!("slate-util-{}.txt", std::process::id()));
        std::fs::write(&path, "text").unwrap();
        assert_eq!(read_backup(&path).as_deref(), Some("text"));
        // Open elsewhere, for reading and writing but not deleting.
        let held = std::fs::OpenOptions::new().read(true).share_mode(1 | 2).open(&path).unwrap();
        discard_backup(&path);
        assert!(path.exists());
        assert_eq!(read_backup(&path), None);
        drop(held);
        assert_eq!(read_backup(&path), None);
        assert!(!path.exists(), "it goes once it can");
        // One that was emptied on purpose is still a backup.
        std::fs::write(&path, "").unwrap();
        assert_eq!(read_backup(&path).as_deref(), Some(""));
        discard_backup(&path);
        assert!(!path.exists());
    }
}
