//! Slate: notes and plain-text files in one light window.
//!
//! One copy runs at a time. Starting Slate again hands any files to the copy that's running, and
//! `slate --quit` asks it to save everything and close, which the installer uses.

#![windows_subsystem = "windows"]

mod app;
mod clipboard;
mod dialog;
mod preview;
mod doc;
mod file_icon;
mod files;
mod gfx;
mod menu;
mod saver;
mod startup;
mod text;
mod theme;
mod update;
mod util;

use windows::Win32::Foundation::{CloseHandle, ERROR_ALREADY_EXISTS, GetLastError, HWND, LPARAM, WPARAM};
use windows::Win32::System::DataExchange::COPYDATASTRUCT;
use windows::Win32::System::LibraryLoader::{LOAD_LIBRARY_SEARCH_SYSTEM32, SetDefaultDllDirectories};
use windows::Win32::System::Ole::{OleInitialize, OleUninitialize};
use windows::Win32::System::Threading::CreateMutexW;
use windows::Win32::UI::HiDpi::{DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetProcessDpiAwarenessContext};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::w;

/// Hands files to the copy that's running, or asks it to quit. Returns true if there was one.
fn pass_to_running(files: &[String], quit: bool) -> bool {
    let Ok(running) = (unsafe { FindWindowW(app::CLASS, None) }) else { return false };
    if running.is_invalid() {
        return false;
    }
    unsafe {
        if quit {
            // Every copy, installed and portable alike, so the installer can replace the exe.
            let mut windows = Vec::new();
            let mut after = None;
            while let Ok(next) = FindWindowExW(None, after, app::CLASS, None) {
                if next.is_invalid() {
                    break;
                }
                windows.push(next);
                after = Some(next);
            }
            for window in windows {
                let mut result = 0usize;
                let _ = SendMessageTimeoutW(window, app::WM_APP_QUIT, WPARAM(0), LPARAM(0), SMTO_NORMAL, 15_000, Some(&mut result));
            }
            return true;
        }
        let text: Vec<u16> = files.join("\n").encode_utf16().collect();
        let data = COPYDATASTRUCT { dwData: app::COPY_OPEN, cbData: (text.len() * 2) as u32, lpData: text.as_ptr() as *mut _ };
        // The running copy brings itself forward, which Windows allows the one that was clicked.
        let _ = windows::Win32::UI::Input::KeyboardAndMouse::SetFocus(None);
        let _ = AllowSetForegroundWindow(ASFW_ANY);
        let mut result = 0usize;
        let _ = SendMessageTimeoutW(running, WM_COPYDATA, WPARAM(0), LPARAM(&data as *const _ as isize), SMTO_NORMAL, 12_000, Some(&mut result));
        // Anything else means it's closing, or stuck, and hasn't taken the files.
        result == 1
    }
}

fn main() {
    // The same for every DLL loaded by name from here on: see build.rs.
    unsafe {
        let _ = SetDefaultDllDirectories(LOAD_LIBRARY_SEARCH_SYSTEM32);
    }
    let mut arguments: Vec<String> = std::env::args().skip(1).collect();
    // After a portable update, wait for the old version to close before anything else.
    update::finish_update(&mut arguments);
    let mut quit = false;
    let mut minimized = false;
    let mut files = Vec::new();
    for argument in arguments {
        match argument.as_str() {
            "--quit" => quit = true,
            startup::MINIMIZED_ARG => minimized = true,
            _ if argument.starts_with("--") => {}
            _ => files.push(std::path::absolute(&argument).map(|p| p.to_string_lossy().into_owned()).unwrap_or(argument)),
        }
    }
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }
    // The name is per user and per data folder, so a portable copy runs beside an installed one.
    let name: Vec<u16> = format!(r"Local\Slate-{:x}", hash(&util::data_dir().to_string_lossy().to_lowercase())).encode_utf16().chain([0]).collect();
    let only_copy = || unsafe {
        let mutex = CreateMutexW(None, false, windows::core::PCWSTR(name.as_ptr()));
        // It can't be opened if it belongs to a copy running as administrator.
        let first = mutex.is_ok() && GetLastError() != ERROR_ALREADY_EXISTS;
        (mutex, first)
    };
    let (mut _mutex, mut first) = only_copy();
    // Held by every copy while it runs, so the installer can wait for them all to close.
    let _running = unsafe { CreateMutexW(None, false, w!(r"Local\Slate.Running")) };
    if quit {
        pass_to_running(&files, true);
        return;
    }
    // Started at sign-in with Slate already open: there's nothing to bring forward.
    if !first && minimized && files.is_empty() {
        return;
    }
    // Another copy without a window is still starting, or closing. Two at once would write over
    // each other's session, so wait for one or the other.
    let started = std::time::Instant::now();
    while !first {
        if pass_to_running(&files, false) {
            return;
        }
        if let Ok(mutex) = _mutex {
            unsafe {
                let _ = CloseHandle(mutex);
            }
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
        (_mutex, first) = only_copy();
        if !first && started.elapsed() > std::time::Duration::from_secs(10) {
            if !minimized {
                unsafe {
                    MessageBoxW(None, w!("Slate is already running, but it isn't answering. Close it, then open Slate again."), w!("Slate"), MB_ICONWARNING);
                }
            }
            return;
        }
    }
    if let Some(start) = util::since_process_start() {
        util::trace(&format!("main reached {:.1} ms after the process started", start / 1000.0));
    }
    unsafe {
        // Drag and drop in RichEdit, and its text object model, need OLE.
        let _ = OleInitialize(None);
    }
    if app::create(&files, minimized).is_none() {
        unsafe {
            MessageBoxW(None, w!("Slate couldn't open its window."), w!("Slate"), MB_ICONERROR);
        }
        return;
    }
    if let Some(start) = util::since_process_start() {
        util::trace(&format!("ready {:.1} ms after the process started", start / 1000.0));
    }
    let mut message = MSG::default();
    unsafe {
        while GetMessageW(&mut message, None, 0, 0).as_bool() {
            if app::translate(&message) {
                continue;
            }
            let _ = TranslateMessage(&message);
            DispatchMessageW(&message);
        }
        OleUninitialize();
    }
    let _ = HWND::default();
}

fn hash(text: &str) -> u64 {
    // FNV-1a: stable between runs, unlike the standard hasher.
    text.bytes().fold(0xcbf2_9ce4_8422_2325u64, |h, b| (h ^ b as u64).wrapping_mul(0x0100_0000_01b3))
}
