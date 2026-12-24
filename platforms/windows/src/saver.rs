//! Saves notes on a thread of their own, so typing in a long note never waits for the disk.
//! Saves for one note are written in order, and the newest body wins if several are queued.

use crate::util::SendHwnd;
use slate_data::Store;
use std::path::PathBuf;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::thread::JoinHandle;
use windows::Win32::UI::WindowsAndMessaging::WM_APP;

/// Posted to the document when a save finishes: `wparam` 1 if it worked, `lparam` the note's id.
pub const WM_NOTE_SAVED: u32 = WM_APP + 70;
/// Posted to the main window after a save, so the note list can refresh.
pub const WM_NOTES_CHANGED: u32 = WM_APP + 71;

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
    pub fn start(database: PathBuf, main: SendHwnd) -> Saver {
        let (tx, rx) = channel();
        let thread = std::thread::Builder::new().name("note saver".into()).spawn(move || run(database, main, rx)).ok();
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

fn run(database: PathBuf, main: SendHwnd, rx: Receiver<SaveReq>) {
    let mut store = Store::open(&database);
    while let Ok(first) = rx.recv() {
        if store.is_err() {
            store = Store::open(&database);
        }
        // Takes everything waiting, keeping only the newest body for each note.
        let mut batch = vec![first];
        while let Ok(next) = rx.try_recv() {
            batch.push(next);
        }
        let quit = batch.iter().any(|req| matches!(req, SaveReq::Quit));
        let mut newest: Vec<(i64, String, SendHwnd)> = Vec::new();
        for req in batch {
            if let SaveReq::Note { id, body, doc } = req {
                newest.retain(|(other, _, _)| *other != id);
                newest.push((id, body, doc));
            }
        }
        for (id, body, doc) in newest {
            let ok = store.as_ref().is_ok_and(|store| save_with_retry(store, id, &body));
            doc.post(WM_NOTE_SAVED, ok as usize, id as isize);
        }
        main.post(WM_NOTES_CHANGED, 0, 0);
        if quit {
            break;
        }
    }
}

fn save_with_retry(store: &Store, id: i64, body: &str) -> bool {
    for attempt in 0..3 {
        if store.save_note(id, body).is_ok() {
            return true;
        }
        std::thread::sleep(std::time::Duration::from_millis(50 << attempt));
    }
    false
}
