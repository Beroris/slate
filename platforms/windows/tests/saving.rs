//! Runs the real `slate.exe` in a folder of its own, and closes, stops or locks it out in the ways
//! that could lose text. Nothing here touches a Slate that's already running: each copy is found
//! by its process, and `SLATE_DATA_DIR` keeps its notes and settings apart.
//!
//! The windows start minimized, so a run doesn't take over the screen. A question does show.

#![cfg(windows)]

use slate_core::settings::{Session, SessionTab, Settings};
use slate_data::Store;
use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant};
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::BOOL;

// The messages Slate's own windows send each other: see app.rs and doc.rs.
const WM_DOC_CLOSE: u32 = WM_APP + 61;
const WM_DOC_SAVE: u32 = WM_APP + 62;
const WM_APP_QUIT: u32 = WM_APP + 80;
const TIMER_BACKUP: usize = 10;
const EM_SETSEL: u32 = 0xB1;
const VK_ESCAPE: usize = 0x1B;

const LONG: Duration = Duration::from_secs(30);

/// One at a time: windows that come and go would take the focus from each other.
static TURN: Mutex<()> = Mutex::new(());

/// A data folder, and a folder of files beside it. Both go at the end.
struct Place {
    root: PathBuf,
    _turn: MutexGuard<'static, ()>,
}

impl Place {
    fn new(name: &str) -> Place {
        let turn = TURN.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        let root = std::env::temp_dir().join(format!("slate-saving-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("data").join("backups")).unwrap();
        Place { root, _turn: turn }
    }

    fn data(&self) -> PathBuf {
        self.root.join("data")
    }

    fn file(&self, name: &str, content: &[u8]) -> PathBuf {
        let path = self.root.join(name);
        std::fs::write(&path, content).unwrap();
        path
    }

    fn backup(&self, name: &str, text: &str) {
        std::fs::write(self.data().join("backups").join(name), text).unwrap();
    }

    fn backups(&self) -> usize {
        std::fs::read_dir(self.data().join("backups")).unwrap().count()
    }

    fn store(&self) -> Store {
        Store::open(&self.data().join("slate.db")).unwrap()
    }

    /// Writes settings that open `tabs`, and keep Slate off the network and away from Orbit.
    fn session(&self, tabs: Vec<SessionTab>) {
        let settings = Settings { check_updates: false, offered_orbit_import: true, dark_file_icons: dark_icons(), session: Session { tabs, active: 0 }, ..Settings::default() };
        std::fs::write(self.data().join("settings.json"), settings.to_json()).unwrap();
    }

    /// Starts Slate and waits until its session is back. It mustn't ask anything.
    fn start(&self) -> Slate {
        let slate = self.start_with(&[]);
        slate.settled();
        slate
    }

    /// Starts Slate with `files` to open, and waits until its session is back or it asks something.
    fn start_with(&self, files: &[&Path]) -> Slate {
        let trace = self.data().join("trace.log");
        let _ = std::fs::remove_file(&trace);
        let child = Command::new(env!("CARGO_BIN_EXE_slate"))
            .arg("--minimized")
            .args(files)
            .env("SLATE_DATA_DIR", self.data())
            .env("SLATE_ORBIT_DB", self.root.join("none.db"))
            .env("SLATE_TRACE", "1")
            .spawn()
            .unwrap();
        // Held by a Slate from the start, so it's stopped even if it never gets ready.
        let mut slate = Slate { child, main: HWND::default(), trace };
        wait_for("Slate to start", || {
            assert!(slate.child.try_wait().unwrap().is_none(), "Slate stopped while it was starting");
            slate.is_ready() || slate.question().is_some()
        });
        slate.main = windows_of(slate.child.id()).into_iter().find(|w| class_of(*w) == "SlateMain").expect("a main window");
        slate
    }
}

impl Drop for Place {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

/// Slate puts its icon choice in the registry when it starts, so the tests keep what's there.
fn dark_icons() -> bool {
    let output = Command::new("reg").args(["query", r"HKCU\Software\Classes\Slate.File\DefaultIcon", "/ve"]).output();
    output.is_ok_and(|output| String::from_utf8_lossy(&output.stdout).trim_end().ends_with(",-3"))
}

fn tab(path: &Path) -> SessionTab {
    SessionTab::File { path: path.to_string_lossy().into_owned(), caret: 0, backup: None, stamp: None, unread: false }
}

fn note(id: i64) -> SessionTab {
    SessionTab::Note { id, caret: 0 }
}

fn wait_for(what: &str, mut done: impl FnMut() -> bool) {
    let started = Instant::now();
    while !done() {
        assert!(started.elapsed() < LONG, "waited too long for {what}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn class_of(window: HWND) -> String {
    let mut name = [0u16; 64];
    let length = unsafe { GetClassNameW(window, &mut name) } as usize;
    String::from_utf16_lossy(&name[..length])
}

unsafe extern "system" fn collect(window: HWND, list: LPARAM) -> BOOL {
    unsafe { (*(list.0 as *mut Vec<HWND>)).push(window) };
    true.into()
}

fn windows_of(process: u32) -> Vec<HWND> {
    let mut all: Vec<HWND> = Vec::new();
    unsafe {
        let _ = EnumWindows(Some(collect), LPARAM(&mut all as *mut _ as isize));
    }
    all.retain(|window| {
        let mut owner = 0;
        unsafe { GetWindowThreadProcessId(*window, Some(&mut owner)) };
        owner == process
    });
    all
}

fn children_of(window: HWND) -> Vec<HWND> {
    let mut all: Vec<HWND> = Vec::new();
    unsafe {
        let _ = EnumChildWindows(Some(window), Some(collect), LPARAM(&mut all as *mut _ as isize));
    }
    all
}

fn send(window: HWND, message: u32, wparam: usize, lparam: isize) -> usize {
    let mut result = 0;
    let answered = unsafe { SendMessageTimeoutW(window, message, WPARAM(wparam), LPARAM(lparam), SMTO_NORMAL, LONG.as_millis() as u32, Some(&mut result)) };
    assert!(answered.0 != 0, "Slate didn't answer message {message:#x}");
    result
}

/// Sends without waiting for the answer, since handling it may bring up a question. Anything sent
/// after it is handled after it, which isn't so for a posted message.
fn notify(window: HWND, message: u32, wparam: usize) {
    unsafe { SendNotifyMessageW(window, message, WPARAM(wparam), LPARAM(0)).unwrap() };
}

fn post(window: HWND, message: u32, wparam: usize, lparam: isize) {
    unsafe { PostMessageW(Some(window), message, WPARAM(wparam), LPARAM(lparam)).unwrap() };
}

fn text_of(window: HWND) -> String {
    let length = send(window, WM_GETTEXTLENGTH, 0, 0);
    let mut buffer = vec![0u16; length + 1];
    let copied = send(window, WM_GETTEXT, buffer.len(), buffer.as_mut_ptr() as isize);
    String::from_utf16_lossy(&buffer[..copied]).replace("\r\n", "\n").replace('\r', "\n")
}

/// A running copy. Dropping it stops it at once, as a crash would.
struct Slate {
    child: Child,
    main: HWND,
    trace: PathBuf,
}

impl Slate {
    fn is_ready(&self) -> bool {
        std::fs::read_to_string(&self.trace).is_ok_and(|text| text.lines().any(|line| line.starts_with("ready ")))
    }

    /// Waits for the rest of the start, after an answer to a question that came up during it.
    fn ready(&self) {
        wait_for("Slate to finish starting", || self.is_ready());
        self.settled();
    }

    fn editors(&self) -> Vec<HWND> {
        children_of(self.main).into_iter().filter(|w| class_of(*w).eq_ignore_ascii_case("RICHEDIT50W")).collect()
    }

    /// The text control of the only tab.
    fn editor(&self) -> HWND {
        let editors = self.editors();
        assert_eq!(editors.len(), 1, "one tab");
        editors[0]
    }

    fn text(&self) -> String {
        text_of(self.editor())
    }

    /// What every tab holds, in order of the alphabet.
    fn texts(&self) -> Vec<String> {
        let mut texts: Vec<String> = self.editors().into_iter().map(text_of).collect();
        texts.sort();
        texts
    }

    /// Types at the start of the text.
    fn type_in(&self, editor: HWND, text: &str) {
        send(editor, EM_SETSEL, 0, 0);
        for unit in text.encode_utf16() {
            send(editor, WM_CHAR, unit as usize, 1);
        }
    }

    fn clear(&self) {
        send(self.editor(), EM_SETSEL, 0, -1);
        send(self.editor(), WM_CLEAR, 0, 0);
        assert_eq!(self.text(), "");
    }

    /// What happens every 15 seconds: unsaved files are backed up and the tabs remembered.
    fn back_up(&self) {
        send(self.main, WM_TIMER, TIMER_BACKUP, 0);
    }

    fn document(&self) -> usize {
        unsafe { GetParent(self.editor()).unwrap().0 as usize }
    }

    /// Asks for a save, as Ctrl+S does. It may bring up a question.
    fn save(&self) {
        notify(self.main, WM_DOC_SAVE, self.document());
    }

    fn close_tab(&self) {
        notify(self.main, WM_DOC_CLOSE, self.document());
    }

    fn question(&self) -> Option<HWND> {
        windows_of(self.child.id()).into_iter().find(|w| class_of(*w) == "SlateDialog" && unsafe { IsWindowVisible(*w).as_bool() })
    }

    /// Waits for a question whose title has `title` in it, and picks the button labelled `label`,
    /// or presses Escape if there's none given.
    fn answer(&self, title: &str, label: Option<&str>) {
        let dialog = self.expect_question(title);
        match label {
            Some(label) => {
                let button = children_of(dialog).into_iter().find(|w| text_of(*w) == label).unwrap_or_else(|| panic!("no button \"{label}\""));
                post(dialog, WM_COMMAND, unsafe { GetDlgCtrlID(button) } as usize, button.0 as isize);
            }
            None => post(dialog, WM_KEYDOWN, VK_ESCAPE, 1),
        }
        wait_for("the question to go", || self.question() != Some(dialog));
    }

    fn expect_question(&self, title: &str) -> HWND {
        wait_for(&format!("a question about \"{title}\""), || self.question().is_some());
        let dialog = self.question().unwrap();
        // Its buttons are made just after it.
        wait_for("the buttons", || !children_of(dialog).is_empty());
        let asked = text_of(dialog);
        assert!(asked.contains(title), "asked \"{asked}\"");
        dialog
    }

    /// Everything asked for so far has been dealt with, and nothing was asked.
    fn settled(&self) {
        send(self.main, WM_NULL, 0, 0);
        if let Some(dialog) = self.question() {
            panic!("asked \"{}\"", text_of(dialog));
        }
    }

    /// Closes Slate as its installer does. It mustn't ask anything.
    fn quit(mut self) {
        notify(self.main, WM_APP_QUIT, 0);
        wait_for("Slate to close", || {
            if let Some(dialog) = self.question() {
                panic!("asked \"{}\"", text_of(dialog));
            }
            self.child.try_wait().unwrap().is_some()
        });
    }

    /// Signs out: Windows asks, tells Slate the session is ending, then stops it.
    fn sign_out(self) -> Duration {
        let started = Instant::now();
        assert_eq!(send(self.main, WM_QUERYENDSESSION, 0, 0), 1);
        send(self.main, WM_ENDSESSION, 1, 0);
        started.elapsed()
    }

    /// Stops it with no warning.
    fn crash(self) {}
}

impl Drop for Slate {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn read(path: &Path) -> String {
    String::from_utf8(std::fs::read(path).unwrap()).unwrap()
}

// --- What a file is made of -----------------------------------------------------------------

/// Windows' text control stops at a NUL, so what follows one has to be kept another way.
#[test]
fn text_after_a_nul_is_kept() {
    let place = Place::new("nul");
    let file = place.file("a.log", b"one\0two\r\nthree\0\0four\r\n");
    place.session(vec![tab(&file)]);
    let slate = place.start();
    assert_eq!(slate.text(), "one\u{2400}two\nthree\u{2400}\u{2400}four\n");
    slate.type_in(slate.editor(), "new ");
    slate.back_up();
    slate.crash();

    let slate = place.start();
    assert_eq!(slate.text(), "new one\u{2400}two\nthree\u{2400}\u{2400}four\n");
    slate.save();
    slate.settled();
    assert_eq!(read(&file), "new one\0two\r\nthree\0\0four\r\n");
    slate.quit();
}

/// The control puts a space, or something else, in place of these.
#[test]
fn characters_the_control_would_change_are_kept() {
    const ODD: &str = "bell \u{7} line \u{2028} paragraph \u{2029} replaced \u{FFFD} object \u{FFFC} none \u{FDD0}\u{FFFF} end\r\n";
    let place = Place::new("odd");
    let file = place.file("a.txt", ODD.as_bytes());
    place.session(vec![tab(&file)]);
    let slate = place.start();
    slate.type_in(slate.editor(), "x");
    slate.save();
    slate.settled();
    assert_eq!(read(&file), format!("x{ODD}"));
    slate.quit();
}

/// RTF is the control's own format, but a file of it is text like any other here.
#[test]
fn an_rtf_file_opens_as_its_text() {
    let place = Place::new("rtf");
    for (name, text) in [("a.rtf", "{\\rtf1\\ansi Some \\b bold\\b0  text\\par}\n"), ("b.rtf", "{\\urtf1 Some text}\n")] {
        let file = place.file(name, text.as_bytes());
        place.session(vec![tab(&file)]);
        let slate = place.start();
        assert_eq!(slate.text(), text);
        slate.type_in(slate.editor(), "x");
        slate.save();
        slate.settled();
        assert_eq!(read(&file), format!("x{text}"));
        slate.quit();
    }
}

#[test]
fn saving_over_characters_that_were_not_read_asks_first() {
    // Half of a pair that means nothing alone, between an A and a B, as UTF-16.
    const BROKEN: &[u8] = &[0xFF, 0xFE, 0x41, 0, 0, 0xD8, 0x42, 0];
    const QUESTION: &str = "Save over text Slate couldn't read?";
    let place = Place::new("unread");
    let file = place.file("a.txt", BROKEN);
    place.session(vec![tab(&file)]);
    let slate = place.start();
    slate.type_in(slate.editor(), "x");
    // Slate still knows after a restart.
    slate.quit();
    let slate = place.start();
    slate.save();
    slate.answer(QUESTION, Some("Cancel"));
    slate.settled();
    assert_eq!(std::fs::read(&file).unwrap(), BROKEN);
    slate.save();
    slate.answer(QUESTION, None);
    slate.settled();
    assert_eq!(std::fs::read(&file).unwrap(), BROKEN);
    slate.save();
    slate.answer(QUESTION, Some("Save anyway"));
    slate.settled();
    let saved: Vec<u8> = "\u{FEFF}xA\u{FFFD}B".encode_utf16().flat_map(|unit| unit.to_le_bytes()).collect();
    assert_eq!(std::fs::read(&file).unwrap(), saved);
    // It's all there to be read now, so there's nothing more to ask.
    slate.type_in(slate.editor(), "y");
    slate.save();
    slate.settled();
    slate.quit();
}

/// A file reloaded after another program rewrote it in another encoding.
#[test]
fn a_file_that_changes_encoding_is_read_again_as_what_it_is() {
    let place = Place::new("encoding");
    let file = place.file("a.txt", b"plain");
    place.session(vec![tab(&file)]);
    let slate = place.start();
    std::fs::write(&file, b"caf\xe9 now").unwrap();
    // Saving looks at the file first.
    slate.save();
    wait_for("the reload", || slate.question().is_some() || slate.text() != "plain");
    slate.settled();
    assert_eq!(slate.text(), "caf\u{e9} now");
    slate.type_in(slate.editor(), "x");
    slate.save();
    slate.settled();
    assert_eq!(std::fs::read(&file).unwrap(), b"xcaf\xe9 now");
    slate.quit();
}

// --- Closing with unsaved work --------------------------------------------------------------

#[test]
fn unsaved_text_survives_a_crash() {
    let place = Place::new("crash");
    let file = place.file("a.txt", b"on disk\r\n");
    place.session(vec![tab(&file)]);
    let slate = place.start();
    slate.type_in(slate.editor(), "mine ");
    slate.back_up();
    slate.crash();
    assert_eq!(read(&file), "on disk\r\n", "a backup isn't a save");

    let slate = place.start();
    assert_eq!(slate.text(), "mine on disk\n");
    // The file hasn't changed since, so there's nothing to ask.
    slate.save();
    slate.settled();
    assert_eq!(read(&file), "mine on disk\r\n");
    slate.quit();
    assert_eq!(place.backups(), 0, "saved, so no backup is left");
}

#[test]
fn closing_keeps_unsaved_files_and_drafts_without_asking() {
    let place = Place::new("close");
    let file = place.file("a.txt", b"file");
    place.backup("draft.txt", "draft");
    place.session(vec![tab(&file), SessionTab::Draft { backup: "draft.txt".into(), caret: 0, title: String::new() }]);
    let slate = place.start();
    assert_eq!(slate.texts(), ["draft", "file"]);
    for editor in slate.editors() {
        slate.type_in(editor, "new ");
    }
    // Not backed up yet: closing does that.
    slate.quit();
    assert_eq!(read(&file), "file");
    for _ in 0..2 {
        let slate = place.start();
        assert_eq!(slate.texts(), ["new draft", "new file"]);
        slate.quit();
    }
    assert_eq!(read(&file), "file");
}

#[test]
fn signing_out_keeps_unsaved_files_and_notes() {
    let place = Place::new("signout");
    let file = place.file("a.txt", b"file");
    let id = place.store().create_note("note", None).unwrap();
    place.session(vec![tab(&file), note(id)]);
    let slate = place.start();
    for editor in slate.editors() {
        slate.type_in(editor, "new ");
    }
    slate.sign_out();
    assert_eq!(place.store().note_body(id).unwrap().as_deref(), Some("new note"));
    assert_eq!(read(&file), "file");
    let slate = place.start();
    assert_eq!(slate.texts(), ["new file", "new note"]);
    slate.quit();
}

#[test]
fn closing_a_tab_asks_and_does_as_its_told() {
    let place = Place::new("tab");
    let file = place.file("a.txt", b"file");
    place.session(vec![tab(&file)]);
    let slate = place.start();
    slate.type_in(slate.editor(), "new ");
    slate.back_up();
    slate.close_tab();
    slate.answer("Save changes to a.txt?", Some("Cancel"));
    slate.settled();
    assert_eq!(slate.text(), "new file");
    slate.close_tab();
    slate.answer("Save changes to a.txt?", Some("Don't save"));
    slate.settled();
    assert!(slate.editors().is_empty());
    assert_eq!(read(&file), "file");
    slate.quit();
    assert_eq!(place.backups(), 0);

    place.session(vec![tab(&file)]);
    let slate = place.start();
    assert_eq!(slate.text(), "file", "text that was let go doesn't come back");
    slate.type_in(slate.editor(), "new ");
    slate.close_tab();
    slate.answer("Save changes to a.txt?", Some("Save"));
    slate.settled();
    assert_eq!(read(&file), "new file");
    slate.quit();
}

/// Makes saving fail partway. Another program shares the file for writing but not deleting, so it
/// can't be swapped, and locks what's in it, so writing over it stops, after the file has grown if it has to.
fn block_writing(file: &Path) -> std::fs::File {
    use std::os::windows::fs::OpenOptionsExt;
    let held = std::fs::OpenOptions::new().read(true).share_mode(1 | 2).open(file).unwrap();
    held.lock_shared().unwrap();
    held
}

/// A save that fails partway leaves the tab as the only place with the whole text, so the tab counts
/// as unsaved even if nothing was typed in it.
#[test]
fn a_failed_save_that_touched_the_file_leaves_the_tab_unsaved() {
    // Saved with one kind of line ending, it's a byte longer.
    const MIXED: &[u8] = b"one\r\ntwo\r\nthree\n";
    let place = Place::new("damaged");
    let file = place.file("a.txt", MIXED);
    place.session(vec![tab(&file)]);
    let slate = place.start();

    let held = block_writing(&file);
    slate.save();
    slate.answer("Couldn't save the file", Some("OK"));
    slate.settled();
    assert_ne!(std::fs::read(&file).unwrap(), MIXED, "the file was touched");
    slate.close_tab();
    slate.answer("Save changes to a.txt?", Some("Cancel"));
    slate.settled();
    assert_eq!(slate.text(), "one\ntwo\nthree\n");

    // It was Slate that changed the file, so saving again doesn't ask about another program.
    held.unlock().unwrap();
    drop(held);
    slate.save();
    slate.settled();
    assert_eq!(read(&file), "one\r\ntwo\r\nthree\r\n");
    slate.close_tab();
    slate.settled();
    assert!(slate.editors().is_empty());
    slate.quit();
}

// --- The database stuck while closing -------------------------------------------------------

#[test]
fn a_note_typed_while_the_database_is_locked_comes_back() {
    for signing_out in [false, true] {
        let place = Place::new("locked");
        let store = place.store();
        let id = store.create_note("note", None).unwrap();
        place.session(vec![note(id)]);
        let slate = place.start();
        let held = store.hold_for_test();
        slate.type_in(slate.editor(), "new ");
        if signing_out {
            // Windows waits five seconds before it stops a program.
            let took = slate.sign_out();
            assert!(took < Duration::from_secs(5), "took {took:?}");
        } else {
            slate.quit();
        }
        drop(held);
        assert_eq!(store.note_body(id).unwrap().as_deref(), Some("note"), "the database was locked");
        for _ in 0..2 {
            place.start().quit();
            // Beside the old one, and only once.
            assert_eq!(store.note_count().unwrap(), 2);
        }
        let bodies: Vec<_> = (id..id + 2).filter_map(|id| store.note_body(id).unwrap()).collect();
        assert_eq!(bodies, ["note", "new note"]);
        assert_eq!(place.backups(), 0);
        drop(store);
    }
}

#[test]
fn slate_can_stay_open_when_clearing_a_note_couldnt_be_saved() {
    let place = Place::new("keepopen");
    let store = place.store();
    let id = store.create_note("note", None).unwrap();
    place.session(vec![note(id)]);
    let slate = place.start();
    let held = store.hold_for_test();
    slate.clear();
    notify(slate.main, WM_APP_QUIT, 0);
    slate.answer("Some of your text couldn't be saved", Some("Keep open"));
    slate.settled();
    assert_eq!(slate.text(), "");
    drop(held);
    wait_for("the note to be saved", || store.note_body(id).unwrap().as_deref() == Some(""));
    slate.quit();
    drop(store);
}

// --- Files changed while Slate was closed ---------------------------------------------------

const CHANGED: &str = "a.txt was changed by another program";

/// Leaves unsaved text in Slate, closes it, then has another program do something to the file and
/// starts Slate again.
fn change_while_closed(name: &str, change: impl Fn(&Path)) -> (Place, PathBuf, Slate) {
    let place = Place::new(name);
    let file = place.file("a.txt", b"old");
    place.session(vec![tab(&file)]);
    let slate = place.start();
    slate.type_in(slate.editor(), "my ");
    slate.quit();
    change(&file);
    let slate = place.start_with(&[]);
    assert_eq!(slate.text(), "my old");
    (place, file, slate)
}

fn by_another_program(file: &Path) {
    std::fs::write(file, "theirs, longer").unwrap();
}

#[test]
fn a_file_changed_while_closed_is_asked_about_until_its_answered() {
    let (place, file, slate) = change_while_closed("changed", by_another_program);
    // The tab in front is asked about as Slate opens. Escape changes nothing.
    slate.answer(CHANGED, None);
    slate.ready();
    // So saving asks again.
    slate.save();
    slate.answer(CHANGED, None);
    slate.settled();
    assert_eq!(read(&file), "theirs, longer");
    assert_eq!(slate.text(), "my old");
    // Nor does closing forget that the file changed.
    slate.quit();
    let slate = place.start_with(&[]);
    slate.answer(CHANGED, Some("Keep my changes"));
    slate.ready();
    assert_eq!(slate.text(), "my old");
    assert_eq!(read(&file), "theirs, longer", "keeping changes isn't saving them");
    slate.save();
    slate.settled();
    assert_eq!(read(&file), "my old");
    slate.quit();
    assert_eq!(place.backups(), 0);
}

#[test]
fn a_file_changed_while_closed_can_be_reloaded() {
    let (place, file, slate) = change_while_closed("reload", by_another_program);
    slate.answer(CHANGED, Some("Reload"));
    slate.ready();
    assert_eq!(slate.text(), "theirs, longer");
    assert_eq!(read(&file), "theirs, longer");
    slate.quit();
    assert_eq!(place.backups(), 0);
}

#[test]
fn a_file_changed_again_while_its_asked_about_is_asked_about_again() {
    let (_place, file, slate) = change_while_closed("again", by_another_program);
    slate.answer(CHANGED, None);
    slate.ready();
    slate.save();
    slate.expect_question(CHANGED);
    std::fs::write(&file, "theirs, longer still").unwrap();
    slate.answer(CHANGED, Some("Keep my changes"));
    slate.answer(CHANGED, None);
    slate.settled();
    assert_eq!(read(&file), "theirs, longer still");
    slate.save();
    slate.answer(CHANGED, Some("Keep my changes"));
    slate.settled();
    assert_eq!(read(&file), "my old");
}

#[test]
fn text_given_up_by_reloading_doesnt_come_back() {
    let place = Place::new("givenup");
    let file = place.file("a.txt", b"old");
    place.session(vec![tab(&file)]);
    let slate = place.start();
    slate.type_in(slate.editor(), "my ");
    slate.back_up();
    by_another_program(&file);
    slate.save();
    slate.answer(CHANGED, Some("Reload"));
    slate.settled();
    // Unsaved again, with nothing typed since the backup.
    let held = block_writing(&file);
    slate.save();
    slate.answer("Couldn't save the file", Some("OK"));
    slate.settled();
    held.unlock().unwrap();
    drop(held);
    slate.back_up();
    assert_eq!(place.backups(), 1, "the tab is unsaved");
    slate.crash();
    assert_eq!(place.start().text(), "theirs, longer");
}

#[test]
fn a_change_of_the_same_length_is_noticed() {
    let (_place, file, slate) = change_while_closed("samelength", |file| std::fs::write(file, "new").unwrap());
    slate.answer(CHANGED, None);
    slate.ready();
    assert_eq!(read(&file), "new");
}

#[test]
fn a_file_changed_while_its_being_opened_is_read_again() {
    let place = Place::new("opening");
    let file = place.file("a.txt", b"one\0two");
    place.session(Vec::new());
    let slate = place.start_with(&[&file]);
    slate.expect_question("doesn't look like text");
    by_another_program(&file);
    slate.answer("doesn't look like text", Some("Open anyway"));
    slate.ready();
    assert_eq!(slate.text(), "theirs, longer");
}

#[test]
fn a_file_deleted_while_closed_is_put_back_by_saving() {
    let (_place, file, slate) = change_while_closed("deleted", |file| std::fs::remove_file(file).unwrap());
    slate.ready();
    slate.save();
    slate.settled();
    assert_eq!(read(&file), "my old");
}

#[test]
fn a_file_with_nothing_unsaved_opens_as_it_is_now() {
    let place = Place::new("clean");
    let file = place.file("a.txt", b"old");
    place.session(vec![tab(&file)]);
    place.start().quit();
    by_another_program(&file);
    let slate = place.start();
    assert_eq!(slate.text(), "theirs, longer");
    slate.settled();
}

// --- Rescued backups ------------------------------------------------------------------------

#[test]
fn a_notes_backup_becomes_a_note_once() {
    let place = Place::new("rescue");
    let store = place.store();
    let changed = store.create_note("older", None).unwrap();
    let saved = store.create_note("already saved", None).unwrap();
    place.backup(&format!("note-{changed}-0.txt"), "newer");
    // The save worked just before Slate stopped.
    place.backup(&format!("note-{saved}-0.txt"), "already saved");
    // Done with, but it couldn't be deleted at the time.
    place.backup("note-9-0.txt", "\0");
    place.session(Vec::new());
    let slate = place.start();
    assert_eq!(slate.text(), "newer");
    slate.quit();
    assert_eq!(place.backups(), 0);
    place.start().quit();
    assert_eq!(store.note_count().unwrap(), 3);
    assert_eq!(store.note_body(changed).unwrap().as_deref(), Some("older"), "the note it came from is left alone");
    drop(store);
}

#[test]
fn a_backup_no_tab_mentions_opens_as_a_draft() {
    let place = Place::new("stray");
    place.backup("1-2-0.txt", "unsaved");
    place.session(Vec::new());
    let slate = place.start();
    assert_eq!(slate.text(), "unsaved");
    slate.quit();
    assert_eq!(place.backups(), 1, "still unsaved, so still backed up");
    let slate = place.start();
    assert_eq!(slate.text(), "unsaved");
}

// --- Characters the file's encoding can't hold ----------------------------------------------

#[test]
fn saving_as_utf8_is_asked_first() {
    const ASKED: &str = "which Windows-1252 can't hold";
    let place = Place::new("utf8");
    let file = place.file("a.txt", b"caf\xe9\r\n");
    place.session(vec![tab(&file)]);
    let slate = place.start();
    slate.type_in(slate.editor(), "\u{2192} ");
    slate.save();
    slate.answer(ASKED, Some("Cancel"));
    slate.settled();
    assert_eq!(std::fs::read(&file).unwrap(), b"caf\xe9\r\n");

    // Another program gets in while the question is up.
    slate.save();
    slate.expect_question(ASKED);
    by_another_program(&file);
    slate.answer(ASKED, Some("Save as UTF-8"));
    slate.answer(CHANGED, None);
    slate.settled();
    assert_eq!(read(&file), "theirs, longer");

    slate.save();
    slate.answer(CHANGED, Some("Keep my changes"));
    slate.answer(ASKED, Some("Save as UTF-8"));
    slate.settled();
    assert_eq!(read(&file), "\u{2192} caf\u{e9}\r\n");
    slate.quit();
    assert_eq!(place.backups(), 0);
}
