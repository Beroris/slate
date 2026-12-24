//! Saves notes on a thread of their own, so typing in a long note never waits for the disk.
//! Saves for one note are written in order, and the newest body wins if several are queued.

use crate::util::SendHwnd;
use slate_data::Store;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::thread::JoinHandle;
use std::time::Duration;
use windows::Win32::UI::WindowsAndMessaging::WM_APP;

/// Posted to the document when a save finishes: `wparam` 1 if it worked, `lparam` the note's id.
pub const WM_NOTE_SAVED: u32 = WM_APP + 70;
/// Posted to the main window after a save, so the note list can refresh.
pub const WM_NOTES_CHANGED: u32 = WM_APP + 71;

/// How long a note that couldn't be saved waits before the next try.
const RETRY: Duration = Duration::from_secs(3);

pub enum SaveReq {
    Note { id: i64, body: String, doc: SendHwnd },
    /// Writes whatever is queued, then stops.
    Quit,
}

pub struct Saver {
    pub tx: Sender<SaveReq>,
    thread: Option<JoinHandle<()>>,
}

impl Saver {
    /// A note that still can't be saved when Slate closes is left in `backups`, and opens as a
    /// draft next time.
    pub fn start(database: PathBuf, backups: PathBuf, main: SendHwnd) -> Saver {
        let (tx, rx) = channel();
        let thread = std::thread::Builder::new().name("note saver".into()).spawn(move || run(database, backups, main, rx)).ok();
        Saver { tx, thread }
    }

    /// Finishes every queued save. Called once, when Slate closes.
    pub fn finish(&mut self) {
        let _ = self.tx.send(SaveReq::Quit);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

fn run(database: PathBuf, backups: PathBuf, main: SendHwnd, rx: Receiver<SaveReq>) {
    let mut store = Store::open(&database);
    // The newest text of each note whose save failed. Its tab may close before a save works.
    let mut unsaved: Vec<(i64, String, SendHwnd)> = Vec::new();
    loop {
        let first = if unsaved.is_empty() {
            rx.recv().map_err(|_| RecvTimeoutError::Disconnected)
        } else {
            rx.recv_timeout(RETRY)
        };
        if store.is_err() {
            store = Store::open(&database);
        }
        // Takes everything waiting, keeping only the newest body for each note.
        let mut batch = Vec::new();
        let mut quit = false;
        match first {
            Ok(first) => batch.push(first),
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => quit = true,
        }
        while let Ok(next) = rx.try_recv() {
            batch.push(next);
        }
        quit |= batch.iter().any(|req| matches!(req, SaveReq::Quit));
        let mut newest = std::mem::take(&mut unsaved);
        for req in batch {
            if let SaveReq::Note { id, body, doc } = req {
                newest.retain(|(other, _, _)| *other != id);
                newest.push((id, body, doc));
            }
        }
        for (id, body, doc) in newest {
            let ok = store.as_ref().is_ok_and(|store| save_with_retry(store, id, &body));
            doc.post(WM_NOTE_SAVED, ok as usize, id as isize);
            if !ok {
                unsaved.push((id, body, doc));
            }
        }
        main.post(WM_NOTES_CHANGED, 0, 0);
        if quit {
            break;
        }
    }
    for (id, body, _) in unsaved {
        set_aside(&backups, id, &body);
    }
}

/// Leaves a note's text among the backups, under a name nothing else uses.
fn set_aside(backups: &Path, id: i64, body: &str) {
    if body.trim().is_empty() {
        return;
    }
    let _ = std::fs::create_dir_all(backups);
    for n in 0..1000 {
        let path = backups.join(format!("note-{id}-{n}.txt"));
        if !path.exists() {
            let _ = crate::util::write_atomic(&path, body.as_bytes());
            return;
        }
    }
}

fn save_with_retry(store: &Store, id: i64, body: &str) -> bool {
    for attempt in 0..3 {
        if store.save_note(id, body).is_ok() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(50 << attempt));
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::Foundation::HWND;

    fn folder(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("slate-saver-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn save(saver: &Saver, id: i64, body: &str) {
        saver.tx.send(SaveReq::Note { id, body: body.into(), doc: SendHwnd::new(HWND::default()) }).unwrap();
    }

    #[test]
    fn a_note_that_never_saves_is_left_in_the_backups() {
        let dir = folder("aside");
        // A folder where the database should be, so it can't be opened.
        std::fs::create_dir_all(dir.join("slate.db")).unwrap();
        for text in ["first run", "second run"] {
            let mut saver = Saver::start(dir.join("slate.db"), dir.join("backups"), SendHwnd::new(HWND::default()));
            save(&saver, 7, "older");
            save(&saver, 7, text);
            saver.finish();
        }
        // The newest text of each run, and the second didn't write over the first.
        assert_eq!(std::fs::read_to_string(dir.join("backups/note-7-0.txt")).unwrap(), "first run");
        assert_eq!(std::fs::read_to_string(dir.join("backups/note-7-1.txt")).unwrap(), "second run");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_failed_save_is_tried_again_without_being_asked() {
        let dir = folder("again");
        let database = dir.join("slate.db");
        let store = Store::open(&database).unwrap();
        let id = store.create_note("old", None).unwrap();
        drop(store);
        for end in ["-wal", "-shm"] {
            let _ = std::fs::remove_file(dir.join(format!("slate.db{end}")));
        }
        std::fs::rename(&database, dir.join("away")).unwrap();
        std::fs::create_dir(&database).unwrap();
        let mut saver = Saver::start(database.clone(), dir.join("backups"), SendHwnd::new(HWND::default()));
        save(&saver, id, "new");
        std::thread::sleep(Duration::from_millis(1000));
        std::fs::remove_dir(&database).unwrap();
        std::fs::rename(dir.join("away"), &database).unwrap();
        std::thread::sleep(RETRY);
        assert_eq!(Store::open(&database).unwrap().note_body(id).unwrap().as_deref(), Some("new"));
        saver.finish();
        assert!(!dir.join("backups").exists());
        let _ = std::fs::remove_dir_all(dir);
    }
}
