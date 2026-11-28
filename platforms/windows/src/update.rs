//! New versions of Slate, from its releases on GitHub, installed with one click.
//!
//! Slate looks shortly after it starts and then once a day (the ⋯ menu can turn that off), or
//! when asked from the ⋯ menu. A newer version downloads straight away, in the background, and is
//! checked against the size and SHA-256 GitHub lists for it. Then an "Update" button appears
//! beside the ⋯ menu:
//!
//! - The installed copy runs the new Setup in its update mode, with no window. Setup replaces the
//!   exe and starts the new version.
//! - The portable copy swaps its own exe for the new one under the same name, so shortcuts to it
//!   and its "Slate settings" folder keep working, and starts it.
//! - Any other copy, such as a build from source, links to the release page instead.
//!
//! Either way Slate closes as it always does, saving notes and backing up unsaved files, so the
//! new version opens with every tab as it was. The check asks GitHub for the latest release and
//! nothing else. Downloads come only from github.com. Network work runs on a thread of its own,
//! which posts what it found to the main window.

use crate::util::{SendHwnd, wide};
use slate_core::update::{self as feed, Download, Kind, Release};
use std::cell::RefCell;
use std::ffi::c_void;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};
use windows::Win32::Foundation::{CloseHandle, HWND, LPARAM};
use windows::Win32::Networking::WinHttp::{
    WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, WINHTTP_FLAG_SECURE, WINHTTP_QUERY_FLAG_NUMBER, WINHTTP_QUERY_STATUS_CODE, WinHttpCloseHandle,
    WinHttpConnect, WinHttpOpen, WinHttpOpenRequest, WinHttpQueryHeaders, WinHttpReadData, WinHttpReceiveResponse, WinHttpSendRequest,
    WinHttpSetTimeouts,
};
use windows::Win32::Security::Cryptography::{BCRYPT_SHA256_ALG_HANDLE, BCryptHash};
use windows::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_SZ, RegGetValueW};
use windows::Win32::System::Threading::{OpenProcess, PROCESS_SYNCHRONIZE, WaitForSingleObject};
use windows::Win32::UI::WindowsAndMessaging::{KillTimer, SetTimer, WM_APP};
use windows::core::PCWSTR;

/// The version this copy compares against. A test build can pretend to be older.
pub const CURRENT: &str = match option_env!("SLATE_TEST_VERSION") {
    Some(version) => version,
    None => env!("CARGO_PKG_VERSION"),
};
/// For testing the whole path without publishing: a local copy of GitHub's answer, whose files'
/// addresses start `https://github.com/local/` and are read from beside it. Never set for a
/// release.
const TEST_FEED: Option<&str> = option_env!("SLATE_TEST_FEED");

/// The worker's news, posted to the main window.
pub const WM_UPDATE: u32 = WM_APP + 81;
/// The first look, a little after starting, then a tick every hour that looks once a day.
pub const TIMER_CHECK: usize = 21;
const FIRST_CHECK_MS: u32 = 10_000;
const TICK_MS: u32 = 60 * 60 * 1000;
const DAY: Duration = Duration::from_secs(24 * 60 * 60);

/// The installer's AppId, which Windows lists the installed app under.
const UNINSTALL_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Uninstall\{B3E5C1A2-7F4D-4C8E-9A61-2D8F5E0B7C39}_is1";
/// The installed copy's download waits here, in Windows' temp folder.
const DOWNLOAD_FOLDER: &str = "Slate update";
/// Passed to the new portable copy with the old one's process id, so it waits for it to go.
pub const AFTER_UPDATE_ARG: &str = "--after-update";

/// Where an update has got to.
#[derive(Clone, Debug, PartialEq)]
pub enum Phase {
    Idle,
    Checking,
    UpToDate,
    /// A newer version is coming down.
    Downloading(String),
    /// Downloaded and checked: one click installs it.
    Ready(String),
    /// Newer, but this copy can't install it: the release page has it.
    Available(String),
    Installing,
    Failed(String),
}

/// What the main window should do with the worker's news.
pub enum Outcome {
    Nothing,
    /// Asked for from the menu: say this.
    Tell(String),
    /// Asked for from the menu, and there.s a new version: offer it now, to install or, for a
    /// copy that can't install it, from its release page.
    Offer,
}

struct Updater {
    main: HWND,
    kind: Kind,
    phase: Phase,
    /// Asked for from the menu, so the answer is shown rather than kept quiet.
    manual: bool,
    last_check: Option<SystemTime>,
    file: Option<PathBuf>,
    page: String,
    cleaned: bool,
}

thread_local! {
    static UPDATER: RefCell<Option<Updater>> = const { RefCell::new(None) };
}

fn with<R>(f: impl FnOnce(&mut Updater) -> R) -> Option<R> {
    UPDATER.with(|updater| updater.borrow_mut().as_mut().map(f))
}

/// What the worker found.
enum Event {
    Found(Release),
    UpToDate,
    Failed(String),
    Downloaded(PathBuf),
    DownloadFailed(String),
}

// --- On the main thread ---------------------------------------------------------------------

/// Sets up the updater for the main window, and the first look a little later.
pub fn start(main: HWND) {
    let kind = this_copy();
    UPDATER.with(|updater| {
        *updater.borrow_mut() =
            Some(Updater { main, kind, phase: Phase::Idle, manual: false, last_check: None, file: None, page: feed::RELEASES_PAGE.to_string(), cleaned: false })
    });
    unsafe {
        SetTimer(Some(main), TIMER_CHECK, FIRST_CHECK_MS, None);
    }
}

/// Where the update has got to.
pub fn phase() -> Phase {
    with(|updater| updater.phase.clone()).unwrap_or(Phase::Idle)
}

/// The hourly tick. `wanted` is the "Check for updates automatically" setting.
pub fn on_timer(wanted: bool) {
    let Some(main) = with(|updater| updater.main) else { return };
    unsafe {
        let _ = KillTimer(Some(main), TIMER_CHECK);
        SetTimer(Some(main), TIMER_CHECK, TICK_MS, None);
    }
    // By the clock on the wall, so a day asleep counts.
    let due = with(|updater| updater.last_check.is_none_or(|at| at.elapsed().map_or(true, |since| since >= DAY))).unwrap_or(false);
    if wanted && due {
        begin(false);
    }
}

/// "Check for updates" in the menu.
pub fn check_now() {
    begin(true);
}

fn begin(manual: bool) {
    let Some((main, kind, clean)) = with(|updater| {
        if matches!(updater.phase, Phase::Checking | Phase::Downloading(_) | Phase::Ready(_) | Phase::Installing) {
            return None;
        }
        updater.phase = Phase::Checking;
        updater.manual = manual;
        updater.last_check = Some(SystemTime::now());
        // By the first look, whatever an earlier update left has long finished with: it can go.
        let clean = !std::mem::replace(&mut updater.cleaned, true);
        Some((SendHwnd::new(updater.main), updater.kind, clean))
    })
    .flatten() else {
        return;
    };
    changed();
    let _ = std::thread::Builder::new().name("update".into()).spawn(move || {
        let post = |event: Event| main.post(WM_UPDATE, 0, Box::into_raw(Box::new(event)) as isize);
        if clean {
            clean_up();
        }
        match check(kind) {
            Err(error) => post(Event::Failed(error)),
            Ok(None) => post(Event::UpToDate),
            Ok(Some(release)) => {
                let download = release.download.clone().filter(|_| kind.installs_itself());
                post(Event::Found(release));
                if let Some(download) = download {
                    post(match fetch(kind, &download) {
                        Ok(file) => Event::Downloaded(file),
                        Err(error) => Event::DownloadFailed(error),
                    });
                }
            }
        }
    });
}

/// The worker's news arrived.
pub fn on_message(lparam: LPARAM) -> Outcome {
    if lparam.0 == 0 {
        return Outcome::Nothing;
    }
    let event = *unsafe { Box::from_raw(lparam.0 as *mut Event) };
    let outcome = with(|updater| match event {
        Event::Found(release) => {
            updater.page = release.page.clone();
            let version = release.version;
            if updater.kind.installs_itself() && release.download.is_some() {
                updater.phase = Phase::Downloading(version);
                Outcome::Nothing
            } else {
                updater.phase = Phase::Available(version.clone());
                if updater.manual { Outcome::Offer } else { Outcome::Nothing }
            }
        }
        Event::UpToDate => {
            updater.phase = Phase::UpToDate;
            if updater.manual { Outcome::Tell(format!("Slate {CURRENT} is the newest version.")) } else { Outcome::Nothing }
        }
        Event::Downloaded(file) => match &updater.phase {
            Phase::Downloading(version) => {
                let version = version.clone();
                updater.phase = Phase::Ready(version.clone());
                updater.file = Some(file);
                if updater.manual { Outcome::Offer } else { Outcome::Nothing }
            }
            _ => Outcome::Nothing,
        },
        Event::Failed(error) | Event::DownloadFailed(error) => {
            if updater.manual {
                updater.phase = Phase::Failed(error.clone());
                Outcome::Tell(error)
            } else {
                // No connection, or GitHub being busy, will pass: stay quiet and look again at
                // the next tick.
                updater.phase = Phase::Idle;
                updater.last_check = None;
                Outcome::Nothing
            }
        }
    })
    .unwrap_or(Outcome::Nothing);
    changed();
    outcome
}

/// The "Update" button comes and goes with the news.
fn changed() {
    if let Some(main) = with(|updater| updater.main) {
        unsafe {
            let _ = windows::Win32::Graphics::Gdi::InvalidateRect(Some(main), None, false);
        }
    }
}

/// Starts installing the downloaded version. On success the caller closes Slate, which lets the
/// new version take over.
pub fn install() -> Result<(), String> {
    let Some((kind, file)) = with(|updater| match (&updater.phase, &updater.file) {
        (Phase::Ready(_), Some(file)) => Some((updater.kind, file.clone())),
        _ => None,
    })
    .flatten() else {
        return Err("There's no update downloaded to install.".into());
    };
    match start_install(kind, &file) {
        Ok(()) => {
            with(|updater| updater.phase = Phase::Installing);
            changed();
            Ok(())
        }
        Err(error) => {
            with(|updater| {
                updater.phase = Phase::Failed(error.clone());
                updater.file = None;
            });
            changed();
            Err(error)
        }
    }
}

/// The new version's release page, with its notes.
pub fn page() -> String {
    let page = with(|updater| updater.page.clone()).unwrap_or_else(|| feed::RELEASES_PAGE.to_string());
    if page.starts_with(feed::DOWNLOADS_FROM) { page } else { feed::RELEASES_PAGE.to_string() }
}

/// The ⋯ menu's item for updates, as the update has got to.
pub fn menu_label() -> String {
    match phase() {
        Phase::Ready(version) => format!("Install Slate {version} and restart"),
        Phase::Available(version) => format!("Get Slate {version}\u{2026}"),
        Phase::Downloading(version) => format!("Downloading Slate {version}\u{2026}"),
        Phase::Checking => "Looking for updates\u{2026}".into(),
        Phase::Installing => "Installing\u{2026}".into(),
        Phase::Idle | Phase::UpToDate | Phase::Failed(_) => "Check for updates".into(),
    }
}

/// Whether the ⋯ menu's item does anything now, rather than wait for news.
pub fn menu_enabled() -> bool {
    !matches!(phase(), Phase::Checking | Phase::Downloading(_) | Phase::Installing)
}

// --- On the worker ---------------------------------------------------------------------------

fn check(kind: Kind) -> Result<Option<Release>, String> {
    let body = get(feed::LATEST_RELEASE, true, 1 << 20)?;
    feed::parse_release(&body, kind, CURRENT)
}

/// Downloads `download`, checks it, and puts it where this kind of copy installs it from.
fn fetch(kind: Kind, download: &Download) -> Result<PathBuf, String> {
    let destination = download_path(kind, download)?;
    let limit = if download.size > 0 { download.size as usize } else { 64 << 20 };
    let body = get(&download.url, false, limit).map_err(|error| {
        if error.starts_with("Couldn't reach") { "Couldn't download the update. Check your connection.".to_string() } else { error }
    })?;
    if download.size > 0 && body.len() as u64 != download.size {
        return Err("The download was cut short. Try again.".into());
    }
    if let Some(expected) = &download.sha256 {
        if sha256_hex(&body).as_deref() != Some(expected.as_str()) {
            return Err("The download didn't match the release. Try again.".into());
        }
    }
    if !body.starts_with(b"MZ") {
        return Err("The download wasn't a program. Try again.".into());
    }
    let cant_save = |folder: &Path| format!("Couldn't save the update in {}.", folder.display());
    let folder = destination.parent().unwrap_or(Path::new("."));
    std::fs::create_dir_all(folder).map_err(|_| cant_save(folder))?;
    let partial = sibling(&destination, ".part");
    std::fs::write(&partial, &body).map_err(|_| cant_save(folder))?;
    let _ = std::fs::remove_file(&destination);
    if std::fs::rename(&partial, &destination).is_err() {
        let _ = std::fs::remove_file(&partial);
        return Err(cant_save(folder));
    }
    Ok(destination)
}

fn sha256_hex(data: &[u8]) -> Option<String> {
    let mut out = [0u8; 32];
    let status = unsafe { BCryptHash(BCRYPT_SHA256_ALG_HANDLE, None, data, &mut out) };
    status.is_ok().then(|| out.iter().map(|byte| format!("{byte:02x}")).collect())
}

/// Closes a WinHTTP handle when it goes.
struct Net(*mut c_void);

impl Drop for Net {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                let _ = WinHttpCloseHandle(self.0);
            }
        }
    }
}

/// GETs `url` over HTTPS, following GitHub's redirects to its file servers, with no more than
/// `limit` bytes back. `api` asks for the API's JSON.
fn get(url: &str, api: bool, limit: usize) -> Result<Vec<u8>, String> {
    if let Some(feed_file) = TEST_FEED {
        return test_get(feed_file, url);
    }
    let offline = || "Couldn't reach GitHub. Check your connection.".to_string();
    let rest = url.strip_prefix("https://").ok_or_else(offline)?;
    let (host, path) = match rest.split_once('/') {
        Some((host, path)) => (host, format!("/{path}")),
        None => (rest, "/".to_string()),
    };
    unsafe {
        let agent = wide(&format!("Slate/{}", env!("CARGO_PKG_VERSION")));
        let session = Net(WinHttpOpen(PCWSTR(agent.as_ptr()), WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, PCWSTR::null(), PCWSTR::null(), 0));
        if session.0.is_null() {
            return Err(offline());
        }
        // Each step gives up rather than wait for ever: resolving, connecting, sending, and each
        // read.
        let _ = WinHttpSetTimeouts(session.0, 10_000, 10_000, 15_000, 30_000);
        let host = wide(host);
        let connection = Net(WinHttpConnect(session.0, PCWSTR(host.as_ptr()), 443, 0));
        if connection.0.is_null() {
            return Err(offline());
        }
        let (verb, path) = (wide("GET"), wide(&path));
        let request = Net(WinHttpOpenRequest(connection.0, PCWSTR(verb.as_ptr()), PCWSTR(path.as_ptr()), PCWSTR::null(), PCWSTR::null(), std::ptr::null(), WINHTTP_FLAG_SECURE));
        if request.0.is_null() {
            return Err(offline());
        }
        let headers: Vec<u16> = if api { "Accept: application/vnd.github+json\r\nX-GitHub-Api-Version: 2022-11-28\r\n" } else { "" }.encode_utf16().collect();
        WinHttpSendRequest(request.0, (!headers.is_empty()).then_some(&headers[..]), None, 0, 0, 0).map_err(|_| offline())?;
        WinHttpReceiveResponse(request.0, std::ptr::null_mut()).map_err(|_| offline())?;
        let (mut status, mut size) = (0u32, 4u32);
        WinHttpQueryHeaders(request.0, WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER, PCWSTR::null(), Some(&mut status as *mut u32 as *mut c_void), &mut size, std::ptr::null_mut())
            .map_err(|_| offline())?;
        match status {
            200 => {}
            404 => return Err("Couldn't find Slate's releases on GitHub.".into()),
            403 | 429 => return Err("GitHub is busy. Try again later.".into()),
            other => return Err(format!("GitHub answered {other}. Try again later.")),
        }
        let mut body = Vec::new();
        let mut chunk = vec![0u8; 64 * 1024];
        loop {
            let mut read = 0u32;
            WinHttpReadData(request.0, chunk.as_mut_ptr() as *mut c_void, chunk.len() as u32, &mut read)
                .map_err(|_| "The download stopped. Check your connection and try again.".to_string())?;
            if read == 0 {
                break;
            }
            body.extend_from_slice(&chunk[..read as usize]);
            if body.len() > limit {
                return Err("GitHub sent more than the release lists. Try again later.".into());
            }
        }
        Ok(body)
    }
}

/// [`get`] for a test build: GitHub's answer and the files come from a folder.
fn test_get(feed_file: &str, url: &str) -> Result<Vec<u8>, String> {
    std::thread::sleep(Duration::from_millis(300));
    let path = if url == feed::LATEST_RELEASE {
        PathBuf::from(feed_file)
    } else {
        let name = url.strip_prefix("https://github.com/local/").filter(|name| feed::is_plain_file_name(name)).ok_or("Not a test file.")?;
        Path::new(feed_file).with_file_name(name)
    };
    std::fs::read(path).map_err(|_| "Couldn't reach GitHub. Check your connection.".to_string())
}

// --- Installing -------------------------------------------------------------------------------

/// Where this kind of copy keeps the new version until it's installed.
fn download_path(kind: Kind, download: &Download) -> Result<PathBuf, String> {
    match kind {
        Kind::Installed => Ok(std::env::temp_dir().join(DOWNLOAD_FOLDER).join(&download.name)),
        // Beside the exe, so moving it into place can't fail for being on another drive.
        Kind::Portable => std::env::current_exe().map(|exe| sibling(&exe, ".new")).map_err(|_| "Couldn't find where Slate is.".to_string()),
        Kind::Other => Err("This copy of Slate can't update itself.".into()),
    }
}

/// `path` with `suffix` added to its whole file name.
fn sibling(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path.file_name().unwrap_or_default().to_os_string();
    name.push(suffix);
    path.with_file_name(name)
}

/// Starts installing the downloaded version. Slate closes straight after.
fn start_install(kind: Kind, file: &Path) -> Result<(), String> {
    match kind {
        Kind::Installed => {
            // Setup's update mode keeps the user's choices as they are, shows nothing, waits for
            // Slate to close, and starts it again when it's done.
            std::process::Command::new(file)
                .args(["/VERYSILENT", "/SUPPRESSMSGBOXES", "/NORESTART", "/UPDATE"])
                .current_dir(std::env::temp_dir())
                .spawn()
                .map_err(|_| "Couldn't start the installer. Try again.".to_string())?;
        }
        Kind::Portable => {
            let exe = std::env::current_exe().map_err(|_| "Couldn't find where Slate is.".to_string())?;
            swap_in(&exe, file)?;
            if std::process::Command::new(&exe).args([AFTER_UPDATE_ARG, &std::process::id().to_string()]).spawn().is_err() {
                // The new version is in place, so opening Slate again starts it.
                return Err("Updated. Open Slate again to start the new version.".into());
            }
        }
        Kind::Other => return Err("This copy of Slate can't update itself.".into()),
    }
    Ok(())
}

/// Puts `new` where `exe` is, keeping the old one as "….old" until it has quit. Windows lets a
/// running exe be renamed, though not deleted.
fn swap_in(exe: &Path, new: &Path) -> Result<(), String> {
    let old = sibling(exe, ".old");
    let _ = std::fs::remove_file(&old);
    std::fs::rename(exe, &old).map_err(|_| "Couldn't make room for the new version.".to_string())?;
    if std::fs::rename(new, exe).is_err() {
        let _ = std::fs::rename(&old, exe);
        return Err("Couldn't put the new version in place.".into());
    }
    Ok(())
}

/// Run first thing at startup, before Slate checks it's the only copy. After a portable update
/// it waits for the old version to close, so the new one isn't turned away as a second copy,
/// and removes it. Takes its arguments out of `args`.
pub fn finish_update(args: &mut Vec<String>) {
    if let Some(at) = args.iter().position(|arg| arg == AFTER_UPDATE_ARG) {
        let pid = args.get(at + 1).and_then(|id| id.parse::<u32>().ok());
        args.drain(at..(at + 1 + pid.is_some() as usize).min(args.len()));
        if let Some(pid) = pid {
            wait_for_exit(pid, 15_000);
        }
        if let Ok(exe) = std::env::current_exe() {
            let _ = std::fs::remove_file(sibling(&exe, ".old"));
        }
    }
}

fn wait_for_exit(pid: u32, ms: u32) {
    unsafe {
        if let Ok(process) = OpenProcess(PROCESS_SYNCHRONIZE, false, pid) {
            let _ = WaitForSingleObject(process, ms);
            let _ = CloseHandle(process);
        }
    }
}

/// Clears what an update left: the old portable exe, a download that never finished, and the
/// Setup that ran.
fn clean_up() {
    if let Ok(exe) = std::env::current_exe() {
        for suffix in [".old", ".new", ".new.part"] {
            let leftover = sibling(&exe, suffix);
            if leftover.exists() {
                let _ = std::fs::remove_file(leftover);
            }
        }
    }
    let folder = std::env::temp_dir().join(DOWNLOAD_FOLDER);
    if folder.exists() {
        let _ = std::fs::remove_dir_all(folder);
    }
}

/// A string value under HKEY_CURRENT_USER.
pub fn read_string(path: &str, name: &str) -> Option<String> {
    let (path, name) = (wide(path), wide(name));
    let mut buffer = vec![0u16; 2048];
    let mut size = (buffer.len() * 2) as u32;
    let status = unsafe {
        RegGetValueW(HKEY_CURRENT_USER, PCWSTR(path.as_ptr()), PCWSTR(name.as_ptr()), RRF_RT_REG_SZ, None, Some(buffer.as_mut_ptr() as *mut c_void), Some(&mut size))
    };
    if status.is_err() {
        return None;
    }
    let length = buffer.iter().position(|&unit| unit == 0).unwrap_or(0);
    Some(String::from_utf16_lossy(&buffer[..length]))
}

/// How this copy updates: by the portable name, or by being where Setup installed Slate.
fn this_copy() -> Kind {
    if crate::util::is_portable() {
        return Kind::Portable;
    }
    let Some(installed) = read_string(UNINSTALL_KEY, "InstallLocation") else { return Kind::Other };
    let same = |a: &Path, b: &Path| match (std::fs::canonicalize(a), std::fs::canonicalize(b)) {
        (Ok(a), Ok(b)) => a.to_string_lossy().eq_ignore_ascii_case(&b.to_string_lossy()),
        _ => false,
    };
    match std::env::current_exe().ok().as_deref().and_then(Path::parent) {
        Some(folder) if same(folder, Path::new(installed.trim())) => Kind::Installed,
        _ => Kind::Other,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sha256_matches_the_standard() {
        assert_eq!(sha256_hex(b"abc").unwrap(), "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad");
        assert_eq!(sha256_hex(b"").unwrap(), "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855");
    }

    #[test]
    fn a_portable_swap_keeps_the_name() {
        let dir = std::env::temp_dir().join(format!("slate-swap-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let exe = dir.join("Slate-1.0.0-Portable.exe");
        let new = sibling(&exe, ".new");
        std::fs::write(&exe, b"old").unwrap();
        std::fs::write(&new, b"new").unwrap();
        swap_in(&exe, &new).unwrap();
        assert_eq!(std::fs::read(&exe).unwrap(), b"new");
        assert_eq!(std::fs::read(sibling(&exe, ".old")).unwrap(), b"old");
        assert!(!new.exists());
        // Nothing to swap in: the old one stays where it was.
        assert!(swap_in(&exe, &new).is_err());
        assert_eq!(std::fs::read(&exe).unwrap(), b"new");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn after_update_arguments_are_taken_out() {
        let mut args = vec!["--after-update".to_string(), "4242999".to_string(), "C:\\notes.txt".to_string()];
        finish_update(&mut args);
        assert_eq!(args, vec!["C:\\notes.txt".to_string()]);
    }
}
