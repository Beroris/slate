//! Saves notes on a thread of their own, so typing in a long note never waits for the disk.
//! A note's text stays in the queue until it's in the database, whatever becomes of its tab. A
//! save that fails is tried again until it works, and meanwhile the text is in a file among the
//! backups, so neither a crash nor closing Slate loses it.

use crate::util::SendHwnd;
use slate_data::Store;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};
use windows::Win32::UI::WindowsAndMessaging::WM_APP;

/// Posted to the document when a save finishes: `wparam` 1 if it worked, `lparam` the note's id.
pub const WM_NOTE_SAVED: u32 = WM_APP + 70;
/// Posted to the main window after a save, so the note list can refresh.
pub const WM_NOTES_CHANGED: u32 = WM_APP + 71;

/// How long a note that couldn't be saved waits before the next try.
const RETRY: Duration = Duration::from_secs(3);

/// A note's newest text on its way to the database.
#[derive(Clone)]
struct Waiting {
    body: Arc<String>,
    doc: SendHwnd,
}

/// The file that holds a note's text while the database doesn't.
struct Kept {
    path: PathBuf,
    /// The text that's in it, if it was written whole.
    body: Option<Arc<String>>,
}

#[derive(Default)]
struct Notes {
    waiting: HashMap<i64, Waiting>,
    kept: HashMap<i64, Kept>,
}

type Shared = Arc<Mutex<Notes>>;

enum Request {
    /// There's something new to save.
    Save,
    /// Tries everything once more, then answers.
    CatchUp(Sender<()>),
    /// Stops at once. Whatever is waiting has been settled.
    Quit,
}

/// Takes notes to save. Every document has one.
#[derive(Clone)]
pub struct SaveQueue {
    tx: Sender<Request>,
    notes: Shared,
}

/// Nothing is ever left half done in there, so a thread that panicked doesn't make it unusable.
fn lock(notes: &Shared) -> MutexGuard<'_, Notes> {
    notes.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

impl Notes {
    /// Puts a waiting note's text in a file, unless it's there already. Returns whether it is.
    fn keep(&mut self, backups: &Path, id: i64) -> bool {
        let Some(note) = self.waiting.get(&id) else { return true };
        if note.body.trim().is_empty() {
            // There's no text to bring back next time, but the note isn't cleared either.
            if let Some(kept) = self.kept.remove(&id) {
                crate::util::discard_backup(&kept.path);
            }
            return false;
        }
        if self.kept.get(&id).and_then(|kept| kept.body.as_ref()).is_some_and(|body| Arc::ptr_eq(body, &note.body)) {
            return true;
        }
        let _ = std::fs::create_dir_all(backups);
        let kept = self.kept.entry(id).or_insert_with(|| {
            // A name nothing else uses: an earlier run may have left one.
            let path = (0u32..).map(|n| backups.join(format!("{NOTE_BACKUP}{id}-{n}.txt"))).find(|path| !path.exists());
            Kept { path: path.unwrap_or_default(), body: None }
        });
        let written = crate::util::write_atomic(&kept.path, note.body.as_bytes()).is_ok();
        if written {
            kept.body = Some(note.body.clone());
        }
        written
    }

    /// Takes a note off the queue, unless newer text came in meanwhile. Once the database has the
    /// text, the file isn't needed.
    fn done(&mut self, id: i64, body: &Arc<String>, saved: bool) {
        if !self.waiting.get(&id).is_some_and(|now| Arc::ptr_eq(&now.body, body)) {
            return;
        }
        self.waiting.remove(&id);
        if saved {
            if let Some(kept) = self.kept.remove(&id) {
                crate::util::discard_backup(&kept.path);
            }
        }
    }
}

/// How the backup of a note is named, before its id.
pub const NOTE_BACKUP: &str = "note-";

impl SaveQueue {
    /// Queues a note's text, in place of any older text still waiting. Returns false if nothing
    /// is there to save it. It's still kept for `settle`.
    pub fn save(&self, id: i64, body: String, doc: SendHwnd) -> bool {
        lock(&self.notes).waiting.insert(id, Waiting { body: Arc::new(body), doc });
        self.tx.send(Request::Save).is_ok()
    }

    /// A note's text, if it's newer than the database's.
    pub fn waiting(&self, id: i64) -> Option<Arc<String>> {
        lock(&self.notes).waiting.get(&id).map(|note| note.body.clone())
    }
}

pub struct Saver {
    pub queue: SaveQueue,
    backups: PathBuf,
    thread: Option<JoinHandle<()>>,
}

impl Saver {
    pub fn start(database: PathBuf, backups: PathBuf, main: SendHwnd) -> Saver {
        let (tx, rx) = channel();
        let notes = Shared::default();
        let (shared, folder) = (notes.clone(), backups.clone());
        let thread = std::thread::Builder::new().name("note saver".into()).spawn(move || run(&database, &folder, main, &shared, &rx)).ok();
        Saver { queue: SaveQueue { tx, notes }, backups, thread }
    }

    /// Waits until every queued save has been tried, but no longer than `limit`.
    pub fn catch_up(&self, limit: Duration) {
        let (done, finished) = channel();
        if self.queue.tx.send(Request::CatchUp(done)).is_ok() {
            let _ = finished.recv_timeout(limit);
        }
    }

    /// Makes sure every queued note is in the database or in a file, which becomes a note of its
    /// own next time. A note in a file stays queued. Takes little longer than `limit`, however
    /// stuck the database is. Returns false if there's text that's in neither.
    pub fn settle(&self, limit: Duration) -> bool {
        // Nearly always enough, and then there's no file to write.
        let quick = limit.min(Duration::from_millis(300));
        self.catch_up(quick);
        let mut notes = lock(&self.queue.notes);
        let waiting: Vec<i64> = notes.waiting.keys().copied().collect();
        if waiting.is_empty() {
            return true;
        }
        let mut safe = true;
        for id in waiting {
            safe &= notes.keep(&self.backups, id);
        }
        drop(notes);
        self.catch_up(limit - quick);
        safe || lock(&self.queue.notes).waiting.is_empty()
    }

    /// Stops the saver, once everything has settled. One that's stuck on the database is left to
    /// end with Slate: what it was saving is in a file, and the database undoes half a save.
    /// Returns whether it stopped.
    pub fn finish(&mut self) -> bool {
        let _ = self.queue.tx.send(Request::Quit);
        let Some(thread) = self.thread.take() else { return true };
        let started = Instant::now();
        while !thread.is_finished() {
            if started.elapsed() > Duration::from_secs(1) {
                return false;
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        thread.join().is_ok()
    }
}

fn run(database: &Path, backups: &Path, main: SendHwnd, notes: &Shared, rx: &Receiver<Request>) {
    let mut store = open(database);
    loop {
        let idle = lock(notes).waiting.is_empty();
        let first = if idle { rx.recv().map_err(|_| RecvTimeoutError::Disconnected) } else { rx.recv_timeout(RETRY) };
        if matches!(first, Err(RecvTimeoutError::Disconnected)) {
            return;
        }
        let mut answers = Vec::new();
        for request in first.into_iter().chain(rx.try_iter()) {
            match request {
                Request::Save => {}
                Request::CatchUp(done) => answers.push(done),
                Request::Quit => return,
            }
        }
        // Saved without holding the queue, so typing never waits for the database.
        let batch: Vec<(i64, Waiting)> = lock(notes).waiting.iter().map(|(id, note)| (*id, note.clone())).collect();
        let mut saved_any = false;
        for (id, note) in batch {
            let mut found = None;
            for attempt in 0..3 {
                found = save(&mut store, database, id, &note.body);
                if found.is_some() {
                    break;
                }
                // The database may be stuck for a long time, so everything waiting goes in files.
                let mut held = lock(notes);
                let waiting: Vec<i64> = held.waiting.keys().copied().collect();
                for id in waiting {
                    held.keep(backups, id);
                }
                drop(held);
                std::thread::sleep(Duration::from_millis(50 << attempt));
            }
            let saved = match found {
                Some(true) => true,
                // Not in the database any more. An empty one was cleared away. Anything else is
                // text with nowhere to go, so its file stays.
                Some(false) if note.body.trim().is_empty() => true,
                Some(false) => {
                    let mut notes = lock(notes);
                    if notes.keep(backups, id) {
                        notes.done(id, &note.body, false);
                    }
                    false
                }
                None => false,
            };
            if saved {
                saved_any = true;
                lock(notes).done(id, &note.body, true);
            }
            note.doc.post(WM_NOTE_SAVED, saved as usize, id as isize);
        }
        if saved_any {
            main.post(WM_NOTES_CHANGED, 0, 0);
        }
        for done in answers {
            let _ = done.send(());
        }
    }
}

fn open(database: &Path) -> Option<Store> {
    let store = Store::open(database).ok()?;
    let _ = store.flush_every_save();
    Some(store)
}

/// Whether the note was saved (`false` if there's no such note), or nothing if the database
/// couldn't be written to.
fn save(store: &mut Option<Store>, database: &Path, id: i64, body: &str) -> Option<bool> {
    // A connection that broke stays broken, so each try after a failure gets a new one. Not where
    // the file has gone: opening it would make an empty one.
    if store.is_none() && database.exists() {
        *store = open(database);
    }
    let saved = store.as_ref().and_then(|store| store.save_note(id, body).ok());
    if saved.is_none() {
        *store = None;
    }
    saved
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

    const LONG: Duration = Duration::from_secs(20);

    fn nobody() -> SendHwnd {
        SendHwnd::new(HWND::default())
    }

    #[test]
    fn a_note_that_never_saves_is_left_in_the_backups() {
        let dir = folder("aside");
        // A folder where the database should be, so it can't be opened.
        std::fs::create_dir_all(dir.join("slate.db")).unwrap();
        for text in ["first run", "second run"] {
            let mut saver = Saver::start(dir.join("slate.db"), dir.join("backups"), nobody());
            saver.queue.save(7, "older".into(), nobody());
            saver.queue.save(7, text.into(), nobody());
            // Opening the note again gets this, not what the database has.
            assert_eq!(saver.queue.waiting(7).unwrap().as_str(), text);
            assert!(saver.settle(LONG));
            saver.finish();
        }
        // The newest text of each run, and the second didn't write over the first.
        assert_eq!(std::fs::read_to_string(dir.join("backups/note-7-0.txt")).unwrap(), "first run");
        assert_eq!(std::fs::read_to_string(dir.join("backups/note-7-1.txt")).unwrap(), "second run");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn says_so_when_a_note_has_nowhere_to_go() {
        let dir = folder("nowhere");
        std::fs::create_dir_all(dir.join("slate.db")).unwrap();
        std::fs::write(dir.join("backups"), "a file where the folder should be").unwrap();
        let mut saver = Saver::start(dir.join("slate.db"), dir.join("backups"), nobody());
        saver.queue.save(7, "text".into(), nobody());
        assert!(!saver.settle(LONG));
        // Still held, so Slate can stay open and try again.
        assert!(saver.queue.waiting(7).is_some());
        saver.finish();
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_locked_database_keeps_nobody_waiting_and_loses_nothing() {
        let dir = folder("locked");
        let database = dir.join("slate.db");
        let store = Store::open(&database).unwrap();
        let id = store.create_note("old", None).unwrap();
        let holder = store.hold_for_test();
        let mut saver = Saver::start(database.clone(), dir.join("backups"), nobody());
        saver.queue.save(id, "new".into(), nobody());
        let started = Instant::now();
        assert!(saver.settle(Duration::from_millis(1500)));
        assert!(started.elapsed() < Duration::from_secs(3), "took {:?}", started.elapsed());
        let file = dir.join(format!("backups/note-{id}-0.txt"));
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "new");
        // Slate stayed open after all: the text is still on its way, and still what opens.
        assert_eq!(saver.queue.waiting(id).unwrap().as_str(), "new");
        saver.queue.save(id, "newer".into(), nobody());
        drop(holder);
        saver.catch_up(LONG);
        assert_eq!(store.note_body(id).unwrap().as_deref(), Some("newer"));
        assert!(saver.queue.waiting(id).is_none());
        assert!(!file.exists(), "the file goes once the note is saved");
        saver.finish();
        drop(store);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn every_waiting_note_is_in_a_file_after_the_first_failure() {
        let dir = folder("several");
        let database = dir.join("slate.db");
        let store = Store::open(&database).unwrap();
        let ids: Vec<i64> = (0..3).map(|_| store.create_note("old", None).unwrap()).collect();
        let holder = store.hold_for_test();
        let mut saver = Saver::start(database.clone(), dir.join("backups"), nobody());
        for &id in &ids {
            saver.queue.save(id, format!("new {id}"), nobody());
        }
        // One note's first try takes the three seconds the database is given to answer.
        std::thread::sleep(Duration::from_millis(4500));
        for &id in &ids {
            assert_eq!(std::fs::read_to_string(dir.join(format!("backups/note-{id}-0.txt"))).unwrap(), format!("new {id}"));
        }
        // A cleared note has no text for a file, so closing would undo the clearing.
        saver.queue.save(ids[0], String::new(), nobody());
        assert!(!saver.settle(Duration::from_millis(400)));
        assert!(!dir.join(format!("backups/note-{}-0.txt", ids[0])).exists());
        drop(holder);
        assert!(saver.settle(LONG));
        assert_eq!(store.note_body(ids[0]).unwrap().as_deref(), Some(""));
        saver.finish();
        drop(store);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_failed_save_is_tried_again_without_being_asked() {
        let dir = folder("again");
        let database = dir.join("slate.db");
        let made = dir.join("made");
        let store = Store::open(&made.with_extension("db")).unwrap();
        let id = store.create_note("old", None).unwrap();
        // Closing the last connection folds the write-ahead log into the file.
        drop(store);
        std::fs::create_dir(&database).unwrap();
        let mut saver = Saver::start(database.clone(), dir.join("backups"), nobody());
        saver.queue.save(id, "new".into(), nobody());
        saver.catch_up(LONG);
        assert!(saver.queue.waiting(id).is_some());
        std::fs::remove_dir(&database).unwrap();
        std::fs::rename(made.with_extension("db"), &database).unwrap();
        std::thread::sleep(RETRY + Duration::from_secs(1));
        assert!(saver.queue.waiting(id).is_none());
        assert_eq!(Store::open(&database).unwrap().note_body(id).unwrap().as_deref(), Some("new"));
        assert!(saver.settle(LONG));
        saver.finish();
        assert_eq!(std::fs::read_dir(dir.join("backups")).unwrap().count(), 0);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_note_deleted_elsewhere_keeps_its_text_in_one_backup() {
        let dir = folder("gone");
        let database = dir.join("slate.db");
        let store = Store::open(&database).unwrap();
        let id = store.create_note("old", None).unwrap();
        let blank = store.create_note("", None).unwrap();
        store.delete_note(id).unwrap();
        store.delete_note(blank).unwrap();
        let mut saver = Saver::start(database, dir.join("backups"), nobody());
        saver.queue.save(blank, "  ".into(), nobody());
        for text in ["one", "one two"] {
            saver.queue.save(id, text.into(), nobody());
            saver.catch_up(LONG);
        }
        assert!(saver.settle(LONG));
        saver.finish();
        let files: Vec<_> = std::fs::read_dir(dir.join("backups")).unwrap().flatten().map(|entry| std::fs::read_to_string(entry.path()).unwrap()).collect();
        assert_eq!(files, ["one two"]);
        drop(store);
        let _ = std::fs::remove_dir_all(dir);
    }
}
