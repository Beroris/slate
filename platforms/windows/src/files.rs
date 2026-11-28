//! Files on disk: writing them safely, the open and save dialogs, and dropped files.

use crate::util::wide;
use std::path::Path;
use windows::Win32::Foundation::HWND;
use windows::Win32::Storage::FileSystem::{MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH, MoveFileExW, REPLACE_FILE_FLAGS, ReplaceFileW};
use windows::Win32::UI::Controls::Dialogs::*;
use windows::Win32::UI::Shell::{DragFinish, DragQueryFileW, HDROP};
use windows::core::PCWSTR;

/// Writes `bytes` to `path` beside it first and swaps the new file in, so a failed write leaves
/// the old one whole. The swap keeps the old file's attributes and permissions. Where that can't
/// be done, such as on some network drives, the file is written directly.
pub fn write_replacing(path: &str, bytes: &[u8]) -> std::io::Result<()> {
    let target = Path::new(path);
    let name = target.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let temp = target.with_file_name(format!(".{name}.slate-{}.tmp", std::process::id()));
    if std::fs::write(&temp, bytes).is_err() {
        return std::fs::write(target, bytes);
    }
    let (to, from) = (wide(path), wide(&temp.to_string_lossy()));
    let swapped = unsafe {
        if target.exists() {
            ReplaceFileW(PCWSTR(to.as_ptr()), PCWSTR(from.as_ptr()), PCWSTR::null(), REPLACE_FILE_FLAGS(0), None, None).is_ok()
        } else {
            MoveFileExW(PCWSTR(from.as_ptr()), PCWSTR(to.as_ptr()), MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH).is_ok()
        }
    };
    if swapped {
        return Ok(());
    }
    let _ = std::fs::remove_file(&temp);
    std::fs::write(target, bytes)
}

/// The files dropped on a window.
pub fn dropped(drop: HDROP) -> Vec<String> {
    let mut paths = Vec::new();
    unsafe {
        let count = DragQueryFileW(drop, u32::MAX, None);
        for index in 0..count {
            let length = DragQueryFileW(drop, index, None) as usize;
            let mut buffer = vec![0u16; length + 1];
            let copied = DragQueryFileW(drop, index, Some(&mut buffer)) as usize;
            paths.push(String::from_utf16_lossy(&buffer[..copied]));
        }
        DragFinish(drop);
    }
    paths
}

const FILTER: &str = "Text and code\0*.txt;*.md;*.markdown;*.json;*.jsonc;*.xml;*.yaml;*.yml;*.ini;*.cfg;*.conf;*.toml;*.csv;*.tsv;*.log;*.rs;*.py;*.js;*.jsx;*.ts;*.tsx;*.c;*.h;*.cpp;*.hpp;*.cs;*.java;*.go;*.rb;*.php;*.sh;*.ps1;*.bat;*.cmd;*.sql;*.css;*.scss;*.html;*.htm;*.svg\0All files\0*.*\0\0";

/// Asks which files to open. Returns their paths, or none if cancelled.
pub fn ask_open(owner: HWND, folder: Option<&str>) -> Vec<String> {
    let filter: Vec<u16> = FILTER.encode_utf16().collect();
    let mut buffer = vec![0u16; 32 * 1024];
    let folder_wide = folder.map(wide);
    let mut dialog = OPENFILENAMEW {
        lStructSize: std::mem::size_of::<OPENFILENAMEW>() as u32,
        hwndOwner: owner,
        lpstrFilter: PCWSTR(filter.as_ptr()),
        lpstrFile: windows::core::PWSTR(buffer.as_mut_ptr()),
        nMaxFile: buffer.len() as u32,
        lpstrInitialDir: folder_wide.as_ref().map_or(PCWSTR::null(), |f| PCWSTR(f.as_ptr())),
        Flags: OFN_EXPLORER | OFN_FILEMUSTEXIST | OFN_PATHMUSTEXIST | OFN_ALLOWMULTISELECT | OFN_NOCHANGEDIR,
        ..Default::default()
    };
    if !unsafe { GetOpenFileNameW(&mut dialog) }.as_bool() {
        return Vec::new();
    }
    // One file: its path. Several: the folder, then each name, each ended by a nul.
    let parts: Vec<String> = buffer.split(|u| *u == 0).take_while(|part| !part.is_empty()).map(String::from_utf16_lossy).collect();
    match parts.as_slice() {
        [] => Vec::new(),
        [one] => vec![one.clone()],
        [folder, names @ ..] => names.iter().map(|name| Path::new(folder).join(name).to_string_lossy().into_owned()).collect(),
    }
}

/// Asks where to save, suggesting `name`. Returns the chosen path.
pub fn ask_save(owner: HWND, name: &str, folder: Option<&str>) -> Option<String> {
    let filter: Vec<u16> = "All files\0*.*\0Text\0*.txt\0Markdown\0*.md\0\0".encode_utf16().collect();
    let mut buffer = vec![0u16; 4096];
    for (slot, unit) in buffer.iter_mut().zip(name.encode_utf16().take(4000)) {
        *slot = unit;
    }
    let folder_wide = folder.map(wide);
    let mut dialog = OPENFILENAMEW {
        lStructSize: std::mem::size_of::<OPENFILENAMEW>() as u32,
        hwndOwner: owner,
        lpstrFilter: PCWSTR(filter.as_ptr()),
        lpstrFile: windows::core::PWSTR(buffer.as_mut_ptr()),
        nMaxFile: buffer.len() as u32,
        lpstrInitialDir: folder_wide.as_ref().map_or(PCWSTR::null(), |f| PCWSTR(f.as_ptr())),
        Flags: OFN_EXPLORER | OFN_OVERWRITEPROMPT | OFN_PATHMUSTEXIST | OFN_NOCHANGEDIR,
        ..Default::default()
    };
    if !unsafe { GetSaveFileNameW(&mut dialog) }.as_bool() {
        return None;
    }
    let end = buffer.iter().position(|u| *u == 0).unwrap_or(buffer.len());
    Some(String::from_utf16_lossy(&buffer[..end]))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn replaces_and_creates_files() {
        let dir = std::env::temp_dir().join(format!("slate-files-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("a.txt");
        let path_text = path.to_string_lossy().into_owned();
        write_replacing(&path_text, b"one").unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"one");
        write_replacing(&path_text, b"two").unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"two");
        // Nothing is left beside it.
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
