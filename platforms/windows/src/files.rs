//! Files on disk: writing them safely, the open and save dialogs, and dropped files.

use crate::util::wide;
use std::fs::{File, OpenOptions};
use std::io::{Seek, SeekFrom, Write};
use std::path::Path;
use windows::Win32::Foundation::HWND;
use windows::Win32::Storage::FileSystem::{MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH, MoveFileExW, REPLACE_FILE_FLAGS, ReplaceFileW};
use windows::Win32::UI::Controls::Dialogs::*;
use windows::Win32::UI::Shell::{DragFinish, DragQueryFileW, HDROP};
use windows::core::PCWSTR;

/// Writes `bytes` to a file beside `path` first and swaps it in, so a write that fails, or a PC
/// that stops partway, leaves the old file whole. The swap keeps the old file's attributes and
/// permissions. Only where no file can be made beside it, or the swap is refused, such as in a
/// folder that can't be written to or on some network drives, is the file itself written over.
pub fn write_replacing(path: &str, bytes: &[u8]) -> std::io::Result<()> {
    let target = Path::new(path);
    let name = target.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let temp = target.with_file_name(format!(".{name}.slate-{}.tmp", std::process::id()));
    let Ok(file) = File::create(&temp) else {
        return write_over(target, bytes);
    };
    // A full disk, most often. Writing over the file itself would then lose the old text too.
    if let Err(error) = fill(file, bytes) {
        let _ = std::fs::remove_file(&temp);
        return Err(error);
    }
    if swap_in(target, &temp) {
        return Ok(());
    }
    if !target.exists() {
        // The swap took the old file away and stopped there. The new one is whole: it goes in.
        if std::fs::rename(&temp, target).is_ok() {
            return Ok(());
        }
        return Err(std::io::Error::other(format!("The new text is in {}", temp.display())));
    }
    let written = write_over(target, bytes);
    let _ = std::fs::remove_file(&temp);
    written
}

/// Writes everything and waits until it's on the disk, so the swap never puts in a file whose
/// text hadn't got there when the power went.
fn fill(mut file: File, bytes: &[u8]) -> std::io::Result<()> {
    file.write_all(bytes)?;
    file.sync_all()
}

fn swap_in(target: &Path, temp: &Path) -> bool {
    let (to, from) = (wide(&target.to_string_lossy()), wide(&temp.to_string_lossy()));
    unsafe {
        if target.exists() {
            ReplaceFileW(PCWSTR(to.as_ptr()), PCWSTR(from.as_ptr()), PCWSTR::null(), REPLACE_FILE_FLAGS(0), None, None).is_ok()
        } else {
            MoveFileExW(PCWSTR(from.as_ptr()), PCWSTR(to.as_ptr()), MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH).is_ok()
        }
    }
}

/// Writes over a file in place. The room is claimed before a byte of it changes, and if the
/// writing fails the old text is put back.
fn write_over(target: &Path, bytes: &[u8]) -> std::io::Result<()> {
    if !target.exists() {
        return fill(File::create(target)?, bytes);
    }
    let old = std::fs::read(target)?;
    let mut file = OpenOptions::new().write(true).open(target)?;
    let written = put(&mut file, old.len(), bytes, |file, bytes| file.write_all(bytes));
    if written.is_err() {
        let _ = put(&mut file, bytes.len(), &old, |file, bytes| file.write_all(bytes));
    }
    written
}

/// Makes `file`, now `length` long, hold just `bytes`. It grows first and shrinks last.
fn put(file: &mut File, length: usize, bytes: &[u8], write: impl Fn(&mut File, &[u8]) -> std::io::Result<()>) -> std::io::Result<()> {
    if bytes.len() > length {
        file.set_len(bytes.len() as u64)?;
    }
    file.seek(SeekFrom::Start(0))?;
    write(file, bytes)?;
    file.set_len(bytes.len() as u64)?;
    file.sync_all()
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

    /// A folder of its own for one test, cleared first.
    fn folder(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("slate-files-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn temp_of(path: &Path) -> std::path::PathBuf {
        path.with_file_name(format!(".{}.slate-{}.tmp", path.file_name().unwrap().to_string_lossy(), std::process::id()))
    }

    #[test]
    fn a_half_written_copy_from_a_crash_does_no_harm() {
        let dir = folder("crash");
        let path = dir.join("a.txt");
        std::fs::write(&path, b"the old text").unwrap();
        // What a crash partway through a save leaves: the old file, and part of the new one.
        std::fs::write(temp_of(&path), b"the ne").unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"the old text");
        write_replacing(&path.to_string_lossy(), b"the new text").unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"the new text");
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn writes_in_place_where_no_copy_can_be_made() {
        let dir = folder("place");
        let path = dir.join("a.txt");
        // A folder where the copy would go stops it being made.
        std::fs::create_dir(temp_of(&path)).unwrap();
        for text in ["a first, longer text", "short", "", "longer once more"] {
            write_replacing(&path.to_string_lossy(), text.as_bytes()).unwrap();
            assert_eq!(std::fs::read(&path).unwrap(), text.as_bytes());
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_file_someone_else_holds_keeps_its_text() {
        use std::os::windows::fs::OpenOptionsExt;
        let dir = folder("held");
        let path = dir.join("a.txt");
        std::fs::write(&path, b"the old text").unwrap();
        // Shared for reading only: neither the swap nor writing over it can work.
        let held = OpenOptions::new().read(true).share_mode(1).open(&path).unwrap();
        assert!(write_replacing(&path.to_string_lossy(), b"new").is_err());
        drop(held);
        assert_eq!(std::fs::read(&path).unwrap(), b"the old text");
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn writing_that_stops_halfway_can_be_put_back() {
        let dir = folder("halfway");
        let path = dir.join("a.txt");
        for (old, new) in [("the old text", "a new text that is longer"), ("the old text, longer", "new")] {
            std::fs::write(&path, old).unwrap();
            let mut file = OpenOptions::new().write(true).open(&path).unwrap();
            let stops = |file: &mut File, bytes: &[u8]| {
                file.write_all(&bytes[..bytes.len() / 2])?;
                Err(std::io::Error::other("stopped"))
            };
            assert!(put(&mut file, old.len(), new.as_bytes(), stops).is_err());
            put(&mut file, new.len(), old.as_bytes(), |file, bytes| file.write_all(bytes)).unwrap();
            drop(file);
            assert_eq!(std::fs::read(&path).unwrap(), old.as_bytes());
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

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
