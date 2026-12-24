//! Saves notes on a thread of their own, so typing in a long note never waits for the disk.
//! A note's text stays in the queue until it's in the database, whatever becomes of its tab: a
//! save that fails is tried again until it works, and `settle` gives it a file if it never does.

use crate::util::SendHwnd;
use slate_data::Store;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::Duration;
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

type Notes = Arc<Mutex<HashMap<i64, Waiting>>>;

enum Request {
    /// There's something new to save.
    Save,
    /// Tries everything once more, then answers.
    CatchUp(Sender<()>),
    Quit,
}

/// Takes notes to save. Every document has one.
#[derive(Clone)]
pub struct SaveQueue {
    tx: Sender<Request>,
    waiting: Notes,
}

/// The queue holds nothing half done, so a thread that panicked doesn't make it unusable.
fn lock(notes: &Notes) -> MutexGuard<'_, HashMap<i64, Waiting>> {
    notes.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

impl SaveQueue {
    /// Queues a note's text, in place of any older text still waiting. Returns false if nothing
    /// is there to save it. It's still kept for `settle`.
    pub fn save(&self, id: i64, body: String, doc: SendHwnd) -> bool {
        lock(&self.waiting).insert(id, Waiting { body: Arc::new(body), doc });
        self.tx.send(Request::Save).is_ok()
    }

    /// A note's text, if it's newer than the database's.
    pub fn waiting(&self, id: i64) -> Option<Arc<String>> {
        lock(&self.waiting).get(&id).map(|note| note.body.clone())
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
        let waiting = Notes::default();
        let (notes, folder) = (waiting.clone(), backups.clone());
        let thread = std::thread::Builder::new().name("note saver".into()).spawn(move || run(&database, &folder, main, &notes, &rx)).ok();
        Saver { queue: SaveQueue { tx, waiting }, backups, thread }
    }

    /// Waits until every queued save has been tried.
    pub fn catch_up(&self) {
        let (done, finished) = channel();
        if self.queue.tx.send(Request::CatchUp(done)).is_ok() {
            let _ = finished.recv();
        }
    }

    /// Tries every queued save, and leaves the text of any note that still can't be saved in the
    /// backups folder, where it opens as a draft next time. Returns false if even that failed.
    pub fn settle(&self) -> bool {
        self.catch_up();
        let mut waiting = lock(&self.queue.waiting);
        waiting.retain(|id, note| set_aside(&self.backups, *id, &note.body, None).is_err());
        waiting.is_empty()
    }

    /// Stops the saver, once everything has settled.
    pub fn finish(&mut self) {
        let _ = self.queue.tx.send(Request::Quit);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

fn run(database: &Path, backups: &Path, main: SendHwnd, notes: &Notes, rx: &Receiver<Request>) {
    let mut store = Store::open(database).ok();
    // Files holding the text of notes that are no longer in the database, by note.
    let mut aside: HashMap<i64, PathBuf> = HashMap::new();
    loop {
        let idle = lock(notes).is_empty();
        let first = if idle { rx.recv().map_err(|_| RecvTimeoutError::Disconnected) } else { rx.recv_timeout(RETRY) };
        let mut quit = matches!(first, Err(RecvTimeoutError::Disconnected));
        let mut answers = Vec::new();
        for request in first.into_iter().chain(rx.try_iter()) {
            match request {
                Request::Save => {}
                Request::CatchUp(done) => answers.push(done),
                Request::Quit => quit = true,
            }
        }
        // Saved without holding the queue, so typing never waits for the disk.
        let batch: Vec<(i64, Waiting)> = lock(notes).iter().map(|(id, note)| (*id, note.clone())).collect();
        let mut saved_any = false;
        for (id, note) in batch {
            let settled = match save(&mut store, database, id, &note.body) {
                Some(true) => true,
                // Not in the database any more. An empty one was cleared away; anything else is
                // text with nowhere to go.
                Some(false) if note.body.trim().is_empty() => true,
                Some(false) => {
                    let kept = set_aside(backups, id, &note.body, aside.get(&id));
                    if let Ok(path) = kept {
                        aside.insert(id, path);
                        remove(notes, id, &note);
                    }
                    false
                }
                None => false,
            };
            if settled {
                saved_any = true;
                remove(notes, id, &note);
            }
            note.doc.post(WM_NOTE_SAVED, settled as usize, id as isize);
        }
        if saved_any {
            main.post(WM_NOTES_CHANGED, 0, 0);
        }
        for done in answers {
            let _ = done.send(());
        }
        if quit {
            break;
        }
    }
}

/// Takes a note off the queue, unless newer text came in meanwhile.
fn remove(notes: &Notes, id: i64, done: &Waiting) {
    let mut notes = lock(notes);
    if notes.get(&id).is_some_and(|now| Arc::ptr_eq(&now.body, &done.body)) {
        notes.remove(&id);
    }
}

/// Whether the note was saved (`false` if there's no such note), or nothing if the database
/// couldn't be written to.
fn save(store: &mut Option<Store>, database: &Path, id: i64, body: &str) -> Option<bool> {
    for attempt in 0..3 {
        // A connection that broke stays broken, so each try after a failure gets a new one. Not
        // where the file has gone: opening it would make an empty one.
        if store.is_none() && database.exists() {
            *store = Store::open(database).ok();
        }
        if let Some(Ok(found)) = store.as_ref().map(|store| store.save_note(id, body)) {
            return Some(found);
        }
        *store = None;
        std::thread::sleep(Duration::from_millis(50 << attempt));
    }
    None
}

/// Leaves a note's text among the backups, in `file` or under a name nothing else uses.
fn set_aside(backups: &Path, id: i64, body: &str, file: Option<&PathBuf>) -> std::io::Result<PathBuf> {
    std::fs::create_dir_all(backups)?;
    let fresh = || (0..).map(|n| backups.join(format!("note-{id}-{n}.txt"))).find(|path| !path.exists());
    let Some(path) = file.cloned().or_else(fresh) else { return Err(std::io::Error::other("no name left")) };
    crate::util::write_atomic(&path, body.as_bytes())?;
    Ok(path)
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
            assert!(saver.settle());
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
        assert!(!saver.settle());
        // Still held, so Slate can stay open and try again.
        assert!(saver.queue.waiting(7).is_some());
        saver.finish();
        std::fs::remove_dir_all(dir).unwrap();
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
        saver.catch_up();
        assert!(saver.queue.waiting(id).is_some());
        std::fs::remove_dir(&database).unwrap();
        std::fs::rename(made.with_extension("db"), &database).unwrap();
        std::thread::sleep(RETRY + Duration::from_secs(1));
        assert!(saver.queue.waiting(id).is_none());
        assert_eq!(Store::open(&database).unwrap().note_body(id).unwrap().as_deref(), Some("new"));
        assert!(saver.settle());
        saver.finish();
        assert!(!dir.join("backups").exists());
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
            saver.catch_up();
        }
        assert!(saver.settle());
        saver.finish();
        let files: Vec<_> = std::fs::read_dir(dir.join("backups")).unwrap().flatten().map(|entry| std::fs::read_to_string(entry.path()).unwrap()).collect();
        assert_eq!(files, ["one two"]);
        drop(store);
        let _ = std::fs::remove_dir_all(dir);
    }
}
