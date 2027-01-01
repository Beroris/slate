//! The main window: the notes sidebar, the tab strip, the find bar, and the documents under them.
//!
//! Everything here is painted with GDI into one buffer, except the text fields and the documents,
//! which are child windows. Menus are Windows' own, so they read well with a screen reader and
//! follow the system's look.

use crate::doc::{self, Content, Disk, FindOptions, Kind, SaveError};
use crate::gfx::{self, Rgb};
use crate::menu::{Corner, Menu};
use crate::saver::{NOTE_BACKUP, Saver, WM_NOTES_CHANGED};
use crate::theme::Theme;
use crate::util::{self, SendHwnd, WM_MOUSELEAVE, key_held, scale, track_leave, wide};
use crate::{file_icon, preview, startup, update};
use slate_core::settings::{NoteSort, Session, SessionTab, Settings, ThemeChoice, WindowPlace};
use slate_core::syntax::Language;
use slate_core::text_file::{self, Encoding, LineEnding};
use slate_data::{Folder, NoteSummary, Scope, Store};
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicIsize, Ordering};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Dwm::{DWMWA_CAPTION_COLOR, DWMWA_TEXT_COLOR, DWMWA_USE_IMMERSIVE_DARK_MODE, DwmSetWindowAttribute};
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::DataExchange::COPYDATASTRUCT;
use windows::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress};
use windows::Win32::System::Time::{FileTimeToSystemTime, SystemTimeToTzSpecificLocalTime};
use windows::Win32::UI::Controls::{EM_GETSEL, EM_SETCUEBANNER, EM_SETSEL};
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::Shell::{DragAcceptFiles, HDROP, ShellExecuteW};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{PCSTR, PCWSTR, w};

mod page;

pub const CLASS: PCWSTR = w!("SlateMain");
/// Sent by `slate --quit`: save everything and close, without asking anything.
pub const WM_APP_QUIT: u32 = WM_APP + 80;
/// `WM_COPYDATA` from a second copy of Slate: files to open, one per line.
pub const COPY_OPEN: usize = 0x534C_0001;
const TIMER_BACKUP: usize = 10;
/// Runs what had to wait while a dialog was up.
const TIMER_AFTER_DIALOG: usize = 11;
/// Brings a preview up to date with its text, a moment after the typing stops.
const TIMER_PREVIEW: usize = 12;
const BACKUP_MS: u32 = 15_000;
const NOTE_LIMIT: usize = 2000;

// Sizes, in device-independent pixels.
const HEAD: i32 = 46;
const SEARCH: i32 = 30;
const TABS: i32 = 40;
const BAR: i32 = 42;
const ROW: i32 = 30;
const NOTE_ROW: i32 = 52;
const SECTION: i32 = 30;
const TAB_MAX: i32 = 220;
/// Corner size for rows, fields and buttons, as the diameter GDI-style helpers take: a 6px radius.
const RADIUS: i32 = 12;
/// The active tab rises from this far below the top of the strip.
const TAB_INSET: i32 = 7;

static MAIN: AtomicIsize = AtomicIsize::new(0);

fn main_hwnd() -> HWND {
    HWND(MAIN.load(Ordering::Relaxed) as *mut _)
}

#[derive(Clone, Debug, PartialEq)]
enum Row {
    Section(String),
    Scope(Scope, &'static str, Option<i64>),
    Folder(i64, String, i64),
    NewFolder,
    Note(usize),
    Empty(&'static str),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Bar {
    Find,
    Replace,
    GoTo,
    NewFolder,
    RenameFolder(i64),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Button {
    NewNote,
    Menu,
    /// Shown beside the menu while a new version is ready.
    Update,
    /// Shown beside the menu for a file that can be previewed.
    Preview,
    /// Above the preview of a web page that isn't allowed all it wants.
    Allow,
    MatchCase,
    WholeWord,
    Previous,
    Next,
    ReplaceOne,
    ReplaceAll,
    CloseBar,
}

struct Fonts {
    ui: HFONT,
    strong: HFONT,
    small: HFONT,
    section: HFONT,
    title: HFONT,
    /// The settings page's title.
    heading: HFONT,
}

impl Fonts {
    fn new(dpi: u32) -> Fonts {
        let face = gfx::ui_face();
        Fonts {
            ui: gfx::create_font(face, scale(13, dpi), 400),
            // Medium, not bold: chosen rows, the active tab, buttons.
            strong: gfx::create_font(face, scale(13, dpi), 500),
            small: gfx::create_font(face, scale(12, dpi), 400),
            section: gfx::create_font(face, scale(12, dpi), 500),
            title: gfx::create_font(face, scale(15, dpi), 600),
            heading: gfx::create_font(face, scale(22, dpi), 600),
        }
    }

    fn free(&self) {
        for font in [self.ui, self.strong, self.small, self.section, self.title, self.heading] {
            unsafe {
                let _ = DeleteObject(font.into());
            }
        }
    }
}

struct App {
    hwnd: HWND,
    dir: PathBuf,
    store: Option<Store>,
    saver: Saver,
    settings: Settings,
    /// The settings file as last written, so nothing is written while nothing changes.
    settings_written: std::cell::RefCell<String>,
    /// There's a settings file that couldn't be read. It's copied before it's written over.
    settings_unread: std::cell::Cell<bool>,
    /// The last session is back. Until then, there's no session here to save over it.
    restored: bool,
    theme: Theme,
    dpi: u32,
    fonts: Fonts,
    field_brush: HBRUSH,
    tabs: Vec<HWND>,
    active: Option<usize>,
    /// Closed tabs, newest last, for Ctrl+Shift+T.
    closed: Vec<SessionTab>,
    /// Notes made this session and not yet written in: closing them leaves nothing behind.
    fresh: HashSet<i64>,
    /// Backups of unsaved files: the document, how many edits it had, and the backup's name.
    backups: HashMap<isize, (u64, String)>,
    search: HWND,
    scope: Scope,
    notes: Vec<NoteSummary>,
    folders: Vec<Folder>,
    total: i64,
    rows: Vec<(Row, i32, i32)>,
    scroll: i32,
    hover_row: Option<usize>,
    /// The note the arrow keys are on while searching.
    cursor: Option<usize>,
    tab_hits: Vec<(RECT, RECT)>,
    hover_tab: Option<usize>,
    /// The button, or tab close cross, under the pointer.
    hover_hot: (Option<usize>, Option<usize>),
    buttons: Vec<(RECT, Button)>,
    /// The button the mouse went down on, until it comes up.
    pressed: Option<Button>,
    /// The pointer is over the notes list, which shows how far down it is.
    over_list: bool,
    /// Dragging the list's thumb: how far down the thumb it was taken hold of.
    thumb_grab: Option<i32>,
    bar: Option<Bar>,
    bar_edit: HWND,
    replace_edit: HWND,
    find_options: FindOptions,
    find_result: String,
    focus_mode: bool,
    /// The sidebar shown over a file for a search, until another tab is chosen.
    peek: bool,
    resizing: bool,
    untitled: u32,
    /// The tabs showing their preview.
    previews: HashSet<isize>,
    /// What the preview holds now.
    preview_shown: Option<Shown>,
    /// The edit count at the last look, and how many looks have found the text still changing.
    preview_seen: (u64, u8),
    /// The web pages allowed scripts and the internet, by tab and path. It's forgotten with the tab.
    allowed: HashMap<isize, String>,
    /// Whether the page last looked at wants more than it's allowed: its tab and edit count, and
    /// the answer.
    preview_wants: (isize, u64, bool),
    /// The settings page, while it's open in place of everything else.
    page: Option<page::Page>,
}

/// What the preview is showing: the tab, its file, and how many edits it had.
#[derive(Clone, PartialEq)]
struct Shown {
    tab: isize,
    path: String,
    edits: u64,
}

// Kept outside App: they're set by messages that arrive while a dialog's caller is paused
// holding App.
thread_local! {
    /// Files handed over while a dialog was up, opened once it closes.
    static WAITING: std::cell::RefCell<Vec<String>> = const { std::cell::RefCell::new(Vec::new()) };
    /// Coming back to Slate while a dialog was up: the tab to look at on disk once it closes.
    static DISK_WAITING: std::cell::Cell<Option<isize>> = const { std::cell::Cell::new(None) };
}

/// Forgets a disk check waiting on this tab: it's being asked about now.
fn settle_disk_waiting(tab: HWND) {
    DISK_WAITING.with(|w| if w.get() == Some(tab.0 as isize) { w.set(None) });
}

fn app() -> Option<&'static mut App> {
    let hwnd = main_hwnd();
    if hwnd.is_invalid() {
        return None;
    }
    unsafe { (GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut App).as_mut() }
}

impl App {
    fn px(&self, value: i32) -> i32 {
        scale(value, self.dpi)
    }

    /// Whether a file, rather than a note, is in front. Files open as a plain editor.
    fn file_in_front(&self) -> bool {
        self.current().is_some_and(|tab| doc::note_id(tab).is_none())
    }

    /// Whether the notes sidebar shows: it has its own switch beside notes and beside files, and
    /// Ctrl+P shows it for a moment over a file.
    fn sidebar_on(&self) -> bool {
        !self.focus_mode && self.page.is_none() && (self.peek || if self.file_in_front() { self.settings.sidebar_with_files } else { self.settings.sidebar_visible })
    }

    fn sidebar_width(&self) -> i32 {
        if self.sidebar_on() { self.px(self.settings.sidebar_width as i32) } else { 0 }
    }

    fn client(&self) -> RECT {
        let mut rect = RECT::default();
        unsafe {
            let _ = GetClientRect(self.hwnd, &mut rect);
        }
        rect
    }

    fn tabs_height(&self) -> i32 {
        if self.focus_mode { 0 } else { self.px(TABS) }
    }

    fn bar_height(&self) -> i32 {
        if self.bar.is_some() { self.px(BAR) } else { 0 }
    }

    fn list_top(&self) -> i32 {
        self.px(HEAD + SEARCH + 10)
    }

    fn doc_rect(&self) -> RECT {
        let client = self.client();
        RECT { left: self.sidebar_width(), top: self.tabs_height() + self.bar_height(), right: client.right, bottom: client.bottom }
    }

    fn current(&self) -> Option<HWND> {
        self.active.and_then(|i| self.tabs.get(i).copied())
    }

    fn context(&self) -> doc::Context {
        doc::Context { main: self.hwnd, saver: self.saver.queue.clone(), theme: self.theme, settings: self.settings.clone() }
    }

    fn settings_path(&self) -> PathBuf {
        self.dir.join("settings.json")
    }

    fn backups_dir(&self) -> PathBuf {
        self.dir.join("backups")
    }

    /// Writes the settings and session, if they've changed since they were last written.
    fn save_settings(&self) {
        let json = self.settings.to_json();
        if *self.settings_written.borrow() == json {
            return;
        }
        let _ = std::fs::create_dir_all(&self.dir);
        if self.settings_unread.get() {
            match std::fs::copy(self.settings_path(), self.dir.join("settings.damaged.json")) {
                Err(error) if error.kind() != std::io::ErrorKind::NotFound => return,
                _ => self.settings_unread.set(false),
            }
        }
        if util::write_atomic(&self.settings_path(), json.as_bytes()).is_ok() {
            *self.settings_written.borrow_mut() = json;
        }
    }

    fn query(&self) -> String {
        window_text(self.search)
    }
}

fn window_text(hwnd: HWND) -> String {
    unsafe {
        let length = GetWindowTextLengthW(hwnd).max(0) as usize;
        let mut buffer = vec![0u16; length + 1];
        let copied = GetWindowTextW(hwnd, &mut buffer).max(0) as usize;
        String::from_utf16_lossy(&buffer[..copied])
    }
}

fn set_window_text(hwnd: HWND, text: &str) {
    let value = wide(text);
    unsafe {
        let _ = SetWindowTextW(hwnd, PCWSTR(value.as_ptr()));
    }
}

fn tell(owner: HWND, text: &str) {
    crate::dialog::tell(owner, text);
}

fn invalidate(hwnd: HWND) {
    unsafe {
        let _ = InvalidateRect(Some(hwnd), None, false);
    }
}

// --- Theme ----------------------------------------------------------------------------------

/// Windows' own menus follow the dark theme only when asked, through uxtheme's unnamed exports.
fn set_menu_theme(dark: bool) {
    unsafe {
        let Ok(module) = util::load_system(w!("uxtheme.dll")) else { return };
        if let Some(set_mode) = GetProcAddress(module, PCSTR(135 as *const u8)) {
            let set_mode: extern "system" fn(i32) -> i32 = std::mem::transmute(set_mode);
            set_mode(if dark { 2 } else { 3 });
        }
        if let Some(flush) = GetProcAddress(module, PCSTR(136 as *const u8)) {
            let flush: extern "system" fn() = std::mem::transmute(flush);
            flush();
        }
    }
}

fn apply_title_bar(hwnd: HWND, theme: &Theme) {
    unsafe {
        let dark = windows::core::BOOL::from(theme.dark);
        let _ = DwmSetWindowAttribute(hwnd, DWMWA_USE_IMMERSIVE_DARK_MODE, &dark as *const _ as *const _, 4);
        if !theme.high_contrast {
            let caption = theme.chrome.colorref();
            let text = theme.text.colorref();
            let _ = DwmSetWindowAttribute(hwnd, DWMWA_CAPTION_COLOR, &caption as *const _ as *const _, 4);
            let _ = DwmSetWindowAttribute(hwnd, DWMWA_TEXT_COLOR, &text as *const _ as *const _, 4);
        }
    }
}

fn apply_theme(state: &mut App) {
    state.theme = Theme::pick(state.settings.theme);
    unsafe {
        let _ = DeleteObject(state.field_brush.into());
    }
    state.field_brush = unsafe { CreateSolidBrush(state.theme.field.colorref()) };
    set_menu_theme(state.theme.dark);
    crate::dialog::set_theme(state.theme);
    crate::menu::set_theme(state.theme);
    apply_title_bar(state.hwnd, &state.theme);
    for &tab in &state.tabs {
        doc::set_theme(tab, state.theme);
    }
    if state.preview_shown.take().is_some() {
        // The page is made in the theme's colours: make it again.
        layout(state);
    }
    invalidate(state.hwnd);
    for edit in [state.search, state.bar_edit, state.replace_edit] {
        invalidate(edit);
    }
}

// --- Notes list -----------------------------------------------------------------------------

fn refresh_notes(state: &mut App) {
    let started = std::time::Instant::now();
    let query = state.query();
    let Some(store) = state.store.as_ref() else { return };
    let scope = if query.trim().is_empty() { state.scope } else if state.scope == Scope::Trash { Scope::Trash } else { Scope::All };
    state.notes = store.list_notes(scope, state.settings.sort, &query, NOTE_LIMIT).unwrap_or_default();
    state.folders = store.folders().unwrap_or_default();
    state.total = store.note_count().unwrap_or(0);
    if let Scope::Folder(id) = state.scope {
        if !state.folders.iter().any(|f| f.id == id) {
            state.scope = Scope::All;
        }
    }
    state.cursor = state.cursor.filter(|i| *i < state.notes.len());
    build_rows(state);
    util::trace_since("note list read", started);
    invalidate(state.hwnd);
}

fn scope_name(state: &App, scope: Scope) -> String {
    match scope {
        Scope::All => "All notes".into(),
        Scope::Pinned => "Pinned".into(),
        Scope::Unfiled => "Not in a folder".into(),
        Scope::Trash => "Trash".into(),
        Scope::Folder(id) => state.folders.iter().find(|f| f.id == id).map(|f| f.name.clone()).unwrap_or_default(),
    }
}

/// Lays the sidebar's rows out top to bottom: the library, the folders, then the notes.
fn build_rows(state: &mut App) {
    let searching = !state.query().trim().is_empty();
    let mut rows = Vec::new();
    if !searching {
        rows.push(Row::Scope(Scope::All, "All notes", Some(state.total)));
        rows.push(Row::Scope(Scope::Pinned, "Pinned", None));
        rows.push(Row::Scope(Scope::Trash, "Trash", None));
        rows.push(Row::Section("Folders".into()));
        for folder in &state.folders {
            rows.push(Row::Folder(folder.id, folder.name.clone(), folder.count));
        }
        rows.push(Row::NewFolder);
        rows.push(Row::Section(scope_name(state, state.scope)));
    } else {
        rows.push(Row::Section(if state.notes.is_empty() { "No matches".into() } else { format!("{} match{}", state.notes.len(), if state.notes.len() == 1 { "" } else { "es" }) }));
    }
    for index in 0..state.notes.len() {
        rows.push(Row::Note(index));
    }
    if state.notes.is_empty() {
        rows.push(Row::Empty(match state.scope {
            _ if searching => "Try fewer words, or part of one.",
            Scope::Trash => "The trash is empty",
            Scope::Pinned => "Right-click a note to pin it.",
            _ => "No notes yet. Ctrl+N makes one.",
        }));
    }
    let mut y = 0;
    state.rows = rows
        .into_iter()
        .map(|row| {
            let height = match row {
                Row::Section(_) => state.px(SECTION),
                Row::Note(_) => state.px(NOTE_ROW),
                _ => state.px(ROW),
            };
            let placed = (row, y, height);
            y += height;
            placed
        })
        .collect();
    clamp_scroll(state);
}

fn list_height(state: &App) -> i32 {
    state.rows.last().map(|(_, y, h)| y + h).unwrap_or(0)
}

fn clamp_scroll(state: &mut App) {
    let visible = state.client().bottom - state.list_top();
    state.scroll = state.scroll.clamp(0, (list_height(state) - visible + state.px(8)).max(0));
}

/// The thumb beside the notes list, when there's more of it than fits.
fn list_thumb(state: &App) -> Option<RECT> {
    let (top, bottom) = (state.list_top(), state.client().bottom - state.px(4));
    let (track, all) = (bottom - top, list_height(state) + state.px(8));
    let visible = state.client().bottom - top;
    if state.sidebar_width() == 0 || all <= visible || track < state.px(60) {
        return None;
    }
    let height = ((visible as i64 * track as i64 / all as i64) as i32).max(state.px(28));
    let y = top + ((track - height) as i64 * state.scroll as i64 / (all - visible) as i64) as i32;
    let right = state.sidebar_width() - state.px(2);
    Some(RECT { left: right - state.px(4), top: y, right, bottom: y + height })
}

/// Whether a point is on the thumb, with a little room to its left. The sidebar's edge, which
/// resizes it, is on the right.
fn on_thumb(state: &App, x: i32, y: i32) -> bool {
    list_thumb(state).is_some_and(|thumb| x >= thumb.left - state.px(4) && x < thumb.right - state.px(1) && y >= thumb.top && y < thumb.bottom)
}

fn drag_thumb(state: &mut App, y: i32) {
    let (Some(grab), Some(thumb)) = (state.thumb_grab, list_thumb(state)) else { return };
    let top = state.list_top();
    let room = (state.client().bottom - state.px(4) - top - (thumb.bottom - thumb.top)).max(1);
    let hidden = list_height(state) + state.px(8) - (state.client().bottom - top);
    state.scroll = ((y - grab - top) as i64 * hidden as i64 / room as i64) as i32;
    clamp_scroll(state);
    invalidate(state.hwnd);
}

fn row_at(state: &App, x: i32, y: i32) -> Option<usize> {
    if x >= state.sidebar_width() || y < state.list_top() {
        return None;
    }
    let at = y - state.list_top() + state.scroll;
    state.rows.iter().position(|(_, top, height)| at >= *top && at < top + height)
}

/// Keeps the keyboard's note on screen.
fn scroll_to_cursor(state: &mut App) {
    let Some(cursor) = state.cursor else { return };
    let Some((_, top, height)) = state.rows.iter().find(|(row, _, _)| *row == Row::Note(cursor)).cloned() else { return };
    let visible = state.client().bottom - state.list_top();
    if top < state.scroll {
        state.scroll = top;
    } else if top + height > state.scroll + visible {
        state.scroll = top + height - visible;
    }
    clamp_scroll(state);
}

fn local_time(unix: i64) -> SYSTEMTIME {
    let ticks = (unix.max(0) as u64) * 10_000_000 + 116_444_736_000_000_000;
    let file_time = FILETIME { dwLowDateTime: ticks as u32, dwHighDateTime: (ticks >> 32) as u32 };
    let mut utc = SYSTEMTIME::default();
    let mut local = SYSTEMTIME::default();
    unsafe {
        let _ = FileTimeToSystemTime(&file_time, &mut utc);
        if SystemTimeToTzSpecificLocalTime(None, &utc, &mut local).is_err() {
            local = utc;
        }
    }
    local
}

/// "14:05" today, "12 Nov" this year, "12 Nov 2025" before.
fn short_date(unix: i64) -> String {
    const MONTHS: [&str; 12] = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];
    let then = local_time(unix);
    let now = local_time(slate_data::now_unix());
    let month = MONTHS[(then.wMonth.clamp(1, 12) - 1) as usize];
    if (then.wYear, then.wMonth, then.wDay) == (now.wYear, now.wMonth, now.wDay) {
        format!("{:02}:{:02}", then.wHour, then.wMinute)
    } else if then.wYear == now.wYear {
        format!("{} {month}", then.wDay)
    } else {
        format!("{} {month} {}", then.wDay, then.wYear)
    }
}

// --- Painting -------------------------------------------------------------------------------

fn paint(state: &mut App) {
    let buffered = gfx::Buffered::begin(state.hwnd);
    let dc = buffered.dc;
    let client = buffered.rect;
    let theme = state.theme;
    state.buttons.clear();
    if state.page.is_some() {
        page::paint(state, dc, client);
        drop(buffered);
        return;
    }
    let sidebar = state.sidebar_width();
    unsafe {
        if sidebar > 0 {
            paint_sidebar(state, dc, RECT { right: sidebar, ..client });
        }
        let right = RECT { left: sidebar, ..client };
        if !state.focus_mode {
            paint_tabs(state, dc, RECT { bottom: state.tabs_height(), ..right });
        }
        if state.bar.is_some() {
            let top = state.tabs_height();
            paint_bar(state, dc, RECT { top, bottom: top + state.bar_height(), ..right });
        }
        if state.tabs.is_empty() {
            paint_empty(state, dc, state.doc_rect());
        } else {
            // Behind the document, should it not cover everything for a moment.
            gfx::fill(dc, &state.doc_rect(), theme.background);
            if let (Some(text), Some(page)) = doc_split(state) {
                // The line between the text and its preview.
                gfx::fill(dc, &RECT { left: text.right, right: page.left, ..text }, theme.divider);
            }
            if let Some(notice) = notice_rect(state) {
                paint_notice(state, dc, notice);
            }
        }
    }
    drop(buffered);
}

unsafe fn paint_sidebar(state: &mut App, dc: HDC, rect: RECT) {
    let theme = state.theme;
    let dpi = state.dpi;
    let px = |v: i32| scale(v, dpi);
    gfx::fill(dc, &rect, theme.sidebar);
    gfx::fill(dc, &RECT { left: rect.right - px(1).max(1), ..rect }, theme.divider);
    unsafe {
        let previous = SelectObject(dc, state.fonts.title.into());
        gfx::text(dc, "Notes", &RECT { left: px(18), top: 0, right: rect.right - px(60), bottom: px(HEAD) }, theme.text, DT_LEFT);
        let middle = px(HEAD) / 2;
        let plus = RECT { left: rect.right - px(12 + 28), top: middle - px(14), right: rect.right - px(12), bottom: middle + px(14) };
        let plus_hot = state.hover_row.is_none() && hovering(state.hwnd, &plus);
        if plus_hot {
            gfx::round_rect(dc, &plus, px(RADIUS), if state.pressed == Some(Button::NewNote) { theme.selection } else { theme.hover });
        }
        gfx::icon(dc, &plus, gfx::Icon::Plus, px(16), if plus_hot { theme.text } else { theme.secondary });
        state.buttons.push((plus, Button::NewNote));
        // The search field: a box with a hairline edge, the edit control inside it.
        let field = RECT { left: px(12), top: px(HEAD), right: rect.right - px(12), bottom: px(HEAD + SEARCH) };
        gfx::edged_rect(dc, &field, px(RADIUS), theme.field, theme.edge);
        // The rows, clipped to the list.
        let top = state.list_top();
        // In logical units, so it holds in a buffer that covers only part of the window.
        let saved = SaveDC(dc);
        let _ = IntersectClipRect(dc, 0, top, rect.right - 1, rect.bottom);
        let active_note = state.current().and_then(doc::note_id);
        for (index, (row, y, height)) in state.rows.iter().enumerate() {
            let y = top + y - state.scroll;
            if y + height < top || y > rect.bottom {
                continue;
            }
            let area = RECT { left: px(8), top: y, right: rect.right - px(9), bottom: y + height };
            let hovered = state.hover_row == Some(index);
            match row {
                Row::Section(label) => {
                    SelectObject(dc, state.fonts.section.into());
                    gfx::text(dc, label, &RECT { left: px(18), top: y + px(8), ..area }, theme.tertiary, DT_LEFT | DT_END_ELLIPSIS);
                }
                Row::Scope(scope, label, count) => {
                    let chosen = state.scope == *scope && state.query().trim().is_empty();
                    paint_simple_row(state, dc, &area, label, count.map(|c| c.to_string()), chosen, hovered);
                }
                Row::Folder(id, name, count) => {
                    let chosen = state.scope == Scope::Folder(*id);
                    paint_simple_row(state, dc, &area, name, Some(count.to_string()), chosen, hovered);
                }
                Row::NewFolder => {
                    if hovered {
                        gfx::round_rect(dc, &area, px(RADIUS), theme.hover);
                    }
                    let glyph = RECT { left: area.left + px(8), right: area.left + px(8 + 16), ..area };
                    gfx::icon(dc, &glyph, gfx::Icon::Plus, px(14), theme.tertiary);
                    SelectObject(dc, state.fonts.ui.into());
                    gfx::text(dc, "New folder", &RECT { left: area.left + px(30), ..area }, if hovered { theme.secondary } else { theme.tertiary }, DT_LEFT);
                }
                Row::Empty(text) => {
                    SelectObject(dc, state.fonts.small.into());
                    gfx::text(dc, text, &RECT { left: area.left + px(10), ..area }, theme.tertiary, DT_LEFT | DT_END_ELLIPSIS);
                }
                Row::Note(index) => {
                    let Some(note) = state.notes.get(*index) else { continue };
                    let chosen = active_note == Some(note.id);
                    let keyed = state.cursor == Some(*index);
                    let row = RECT { top: area.top + px(1), bottom: area.bottom - px(1), ..area };
                    if chosen || hovered || keyed {
                        gfx::round_rect(dc, &row, px(RADIUS), if chosen { theme.selection } else { theme.hover });
                    }
                    if keyed && !chosen {
                        frame(dc, &row, px(RADIUS), theme.accent);
                    }
                    let inner = RECT { left: area.left + px(10), right: area.right - px(10), ..area };
                    SelectObject(dc, state.fonts.small.into());
                    let date = short_date(note.updated_at);
                    let date_width = gfx::text_width(dc, &date);
                    // With nothing under the title, it sits in the middle of the row.
                    let first = if note.preview.is_empty() { inner } else { RECT { top: area.top + px(7), bottom: area.top + px(27), ..inner } };
                    gfx::text(dc, &date, &first, theme.tertiary, DT_RIGHT);
                    let title_rect = RECT { right: inner.right - date_width - px(8), ..first };
                    SelectObject(dc, state.fonts.strong.into());
                    let title = if note.title.is_empty() { "Untitled note" } else { &note.title };
                    gfx::text(dc, title, &title_rect, if note.title.is_empty() { theme.tertiary } else { theme.text }, DT_LEFT | DT_END_ELLIPSIS);
                    SelectObject(dc, state.fonts.small.into());
                    gfx::text(dc, &note.preview, &RECT { top: area.top + px(25), bottom: area.top + px(44), ..inner }, theme.tertiary, DT_LEFT | DT_END_ELLIPSIS);
                }
            }
        }
        if state.over_list || state.thumb_grab.is_some() {
            if let Some(thumb) = list_thumb(state) {
                let ink = theme.sidebar.mix(theme.text, if state.thumb_grab.is_some() { 0.42 } else { 0.24 });
                gfx::round_rect(dc, &thumb, thumb.right - thumb.left, ink);
            }
        }
        let _ = RestoreDC(dc, saved);
        SelectObject(dc, previous);
    }
}

unsafe fn paint_simple_row(state: &App, dc: HDC, area: &RECT, label: &str, count: Option<String>, chosen: bool, hovered: bool) {
    let theme = state.theme;
    let dpi = state.dpi;
    let px = |v: i32| scale(v, dpi);
    if chosen || hovered {
        gfx::round_rect(dc, area, px(RADIUS), if chosen { theme.selection } else { theme.hover });
    }
    unsafe {
        SelectObject(dc, if chosen { state.fonts.strong.into() } else { state.fonts.ui.into() });
    }
    let inner = RECT { left: area.left + px(10), right: area.right - px(10), ..*area };
    if let Some(count) = count {
        unsafe {
            SelectObject(dc, state.fonts.small.into());
        }
        gfx::text(dc, &count, &inner, theme.tertiary, DT_RIGHT);
        unsafe {
            SelectObject(dc, if chosen { state.fonts.strong.into() } else { state.fonts.ui.into() });
        }
    }
    gfx::text(dc, label, &RECT { right: inner.right - px(34), ..inner }, if chosen { theme.text } else { theme.secondary }, DT_LEFT | DT_END_ELLIPSIS);
}

fn frame(dc: HDC, rect: &RECT, radius: i32, color: Rgb) {
    gfx::round_frame(dc, rect, radius, color);
}

fn hovering(hwnd: HWND, rect: &RECT) -> bool {
    let mut point = POINT::default();
    unsafe {
        let _ = GetCursorPos(&mut point);
        let _ = ScreenToClient(hwnd, &mut point);
    }
    point.x >= rect.left && point.x < rect.right && point.y >= rect.top && point.y < rect.bottom
}

fn tab_label(hwnd: HWND) -> (String, bool, bool) {
    match doc::info(hwnd) {
        Some(info) => (info.title, info.dirty, info.failed),
        None => (String::new(), false, false),
    }
}

/// Where each tab goes: its whole area and its close button. Tabs shrink to fit.
/// The "Update" button's label, while there's a new version to have.
fn update_label() -> Option<&'static str> {
    matches!(update::phase(), update::Phase::Ready(_) | update::Phase::Available(_)).then_some("Update")
}

/// The width the "Update" button takes, with its gap, or 0.
fn update_width(state: &App, dc: HDC) -> i32 {
    let Some(label) = update_label() else { return 0 };
    unsafe {
        let previous = SelectObject(dc, state.fonts.strong.into());
        let width = gfx::text_width(dc, label) + scale(24 + 6, state.dpi);
        SelectObject(dc, previous);
        width
    }
}

/// The width the preview button takes, with its gap, or 0 for a tab with nothing to preview.
fn preview_width(state: &App) -> i32 {
    if state.current().is_some_and(|tab| previewable(tab).is_some()) { state.px(30 + 4) } else { 0 }
}

fn layout_tabs(state: &mut App, dc: HDC, strip: &RECT) {
    let dpi = state.dpi;
    let px = |v: i32| scale(v, dpi);
    let room = strip.right - strip.left - px(6 + 52) - update_width(state, dc) - preview_width(state);
    let widths: Vec<i32> = state
        .tabs
        .iter()
        .map(|&tab| {
            let (title, _, _) = tab_label(tab);
            // The active tab's label is medium weight, so every tab is measured that way and
            // doesn't change width when chosen.
            let previous = unsafe { SelectObject(dc, state.fonts.strong.into()) };
            let width = gfx::text_width(dc, &title);
            unsafe {
                SelectObject(dc, previous);
            }
            (width + px(14 + 34)).clamp(px(90), px(TAB_MAX))
        })
        .collect();
    let total: i32 = widths.iter().sum();
    let shrink = if total > room && total > 0 { room as f32 / total as f32 } else { 1.0 };
    let mut x = strip.left + px(6);
    state.tab_hits = widths
        .iter()
        .map(|&width| {
            let width = ((width as f32 * shrink) as i32).max(px(44));
            let area = RECT { left: x, top: strip.top, right: x + width, bottom: strip.bottom };
            // Centred in the raised part of the tab.
            let middle = (area.top + px(TAB_INSET) + area.bottom) / 2;
            let close = RECT { left: area.right - px(28), top: middle - px(10), right: area.right - px(8), bottom: middle + px(10) };
            x += width;
            (area, close)
        })
        .collect();
}

unsafe fn paint_tabs(state: &mut App, dc: HDC, strip: RECT) {
    let theme = state.theme;
    let dpi = state.dpi;
    let px = |v: i32| scale(v, dpi);
    gfx::fill(dc, &strip, theme.chrome);
    let line = px(1).max(1);
    // Strip contents sit centred in the part below the active tab's inset.
    let middle = (strip.top + px(TAB_INSET) + strip.bottom) / 2;
    unsafe {
        let previous = SelectObject(dc, state.fonts.ui.into());
        layout_tabs(state, dc, &strip);
        // Tabs are rounded at the top only: draw them taller and clip off the bottom.
        let raised = |area: &RECT| RECT { top: area.top + px(TAB_INSET), bottom: area.bottom + px(RADIUS), ..*area };
        let saved = SaveDC(dc);
        let _ = IntersectClipRect(dc, strip.left, strip.top, strip.right, strip.bottom - line);
        for index in 0..state.tabs.len() {
            let (area, _) = state.tab_hits[index];
            if state.hover_tab == Some(index) && state.active != Some(index) {
                gfx::round_rect(dc, &raised(&area), px(RADIUS + 4), theme.hover);
            } else if state.active != Some(index) && state.active != Some(index + 1) && state.hover_tab != Some(index + 1) && index + 1 < state.tabs.len() {
                // A short divider between two resting tabs.
                gfx::fill(dc, &RECT { left: area.right - line, top: middle - px(8), bottom: middle + px(8), ..area }, theme.divider);
            }
        }
        let _ = RestoreDC(dc, saved);
        gfx::fill(dc, &RECT { top: strip.bottom - line, ..strip }, theme.divider);
        // The active tab is part of the page under it, as in Obsidian: no line between them.
        if let Some(active) = state.active.filter(|&a| a < state.tab_hits.len()) {
            let saved = SaveDC(dc);
            let _ = IntersectClipRect(dc, strip.left, strip.top, strip.right, strip.bottom);
            let area = state.tab_hits[active].0;
            gfx::round_rect(dc, &raised(&area), px(RADIUS + 4), theme.background);
            let _ = RestoreDC(dc, saved);
        }
        for (index, &tab) in state.tabs.iter().enumerate() {
            let (area, close) = state.tab_hits[index];
            let chosen = state.active == Some(index);
            let hovered = state.hover_tab == Some(index);
            let label_area = RECT { top: area.top + px(TAB_INSET), ..area };
            let (title, dirty, failed) = tab_label(tab);
            let ink = if failed { theme.danger } else if chosen { theme.text } else { theme.secondary };
            SelectObject(dc, if chosen { state.fonts.strong.into() } else { state.fonts.ui.into() });
            gfx::text(dc, &title, &RECT { left: area.left + px(12), right: close.left - px(4), ..label_area }, ink, DT_LEFT | DT_END_ELLIPSIS);
            let close_hot = hovering(state.hwnd, &close);
            let dot = |size: i32| {
                let (cx, cy) = ((close.left + close.right) / 2, (close.top + close.bottom) / 2);
                RECT { left: cx - size / 2, top: cy - size / 2, right: cx - size / 2 + size, bottom: cy - size / 2 + size }
            };
            if close_hot {
                gfx::round_rect(dc, &close, px(RADIUS), theme.selection);
                gfx::icon(dc, &close, gfx::Icon::Close, px(14), theme.text);
            } else if dirty {
                // Unsaved changes: a dot where the cross goes, as editors do.
                gfx::round_rect(dc, &dot(px(7)), px(7), theme.secondary);
            } else if hovered || chosen {
                gfx::icon(dc, &close, gfx::Icon::Close, px(14), theme.tertiary);
            }
        }
        let menu = RECT { left: strip.right - px(8 + 30), top: middle - px(14), right: strip.right - px(8), bottom: middle + px(14) };
        let menu_hot = hovering(state.hwnd, &menu);
        if menu_hot {
            gfx::round_rect(dc, &menu, px(RADIUS), theme.hover);
        }
        gfx::icon(dc, &menu, gfx::Icon::More, px(16), if menu_hot { theme.text } else { theme.secondary });
        state.buttons.push((menu, Button::Menu));
        let mut edge = menu.left;
        if let Some(tab) = state.current().filter(|&tab| previewable(tab).is_some()) {
            let area = RECT { left: edge - px(4 + 30), right: edge - px(4), ..menu };
            let on = state.previews.contains(&(tab.0 as isize));
            let hot = hovering(state.hwnd, &area);
            if on {
                gfx::round_rect(dc, &area, px(RADIUS), if hot { theme.accent_soft.mix(theme.accent, 0.12) } else { theme.accent_soft });
            } else if hot {
                gfx::round_rect(dc, &area, px(RADIUS), if state.pressed == Some(Button::Preview) { theme.selection } else { theme.hover });
            }
            gfx::icon(dc, &area, gfx::Icon::Read, px(16), if on { theme.accent } else if hot { theme.text } else { theme.secondary });
            state.buttons.push((area, Button::Preview));
            edge = area.left;
        }
        if let Some(label) = update_label() {
            // Quiet: the accent faded into the strip, with accent text.
            let width = update_width(state, dc) - px(6);
            let area = RECT { left: edge - px(6) - width, top: middle - px(13), right: edge - px(6), bottom: middle + px(13) };
            let fill = if hovering(state.hwnd, &area) { theme.accent_soft.mix(theme.accent, 0.12) } else { theme.accent_soft };
            gfx::round_rect(dc, &area, px(RADIUS), fill);
            SelectObject(dc, state.fonts.strong.into());
            gfx::text(dc, label, &area, theme.accent, DT_CENTER);
            state.buttons.push((area, Button::Update));
        }
        SelectObject(dc, previous);
    }
}

unsafe fn paint_bar(state: &mut App, dc: HDC, bar: RECT) {
    let theme = state.theme;
    let dpi = state.dpi;
    let px = |v: i32| scale(v, dpi);
    // On the page, so the active tab flows into it.
    gfx::fill(dc, &bar, theme.background);
    gfx::fill(dc, &RECT { top: bar.bottom - px(1).max(1), ..bar }, theme.divider);
    let Some(mode) = state.bar else { return };
    unsafe {
        let previous = SelectObject(dc, state.fonts.ui.into());
        let (label, field_width) = match mode {
            Bar::Find | Bar::Replace => ("Find", 260),
            Bar::GoTo => ("Go to line", 120),
            Bar::NewFolder => ("New folder", 260),
            Bar::RenameFolder(_) => ("Rename folder", 260),
        };
        let mut x = bar.left + px(14);
        let label_width = gfx::text_width(dc, label);
        gfx::text(dc, label, &RECT { left: x, right: x + label_width, ..bar }, theme.secondary, DT_LEFT);
        x += label_width + px(10);
        let field = RECT { left: x, top: bar.top + px(7), right: x + px(field_width), bottom: bar.bottom - px(7) };
        gfx::edged_rect(dc, &field, px(RADIUS), theme.field, theme.edge);
        x = field.right + px(8);
        if mode == Bar::Replace {
            let replace_field = RECT { left: x, top: field.top, right: x + px(220), bottom: field.bottom };
            gfx::edged_rect(dc, &replace_field, px(RADIUS), theme.field, theme.edge);
            x = replace_field.right + px(8);
        }
        let hwnd = state.hwnd;
        let pressed = state.pressed;
        let mut pushed = Vec::new();
        // Quiet buttons: no fill until hovered; switched-on toggles take the soft accent.
        let mut button = |label: &str, icon: Option<gfx::Icon>, kind: Button, on: bool, x: &mut i32| {
            let width = if icon.is_some() { px(28) } else { gfx::text_width(dc, label) + px(18) };
            let area = RECT { left: *x, top: bar.top + px(7), right: *x + width, bottom: bar.bottom - px(7) };
            let hot = hovering(hwnd, &area);
            if on {
                gfx::round_rect(dc, &area, px(RADIUS), if hot { theme.accent_soft.mix(theme.accent, 0.12) } else { theme.accent_soft });
            } else if hot {
                gfx::round_rect(dc, &area, px(RADIUS), if pressed == Some(kind) { theme.selection.mix(theme.text, 0.08) } else { theme.selection });
            }
            let ink = if on { theme.accent } else if hot { theme.text } else { theme.secondary };
            match icon {
                Some(icon) => gfx::icon(dc, &area, icon, px(16), ink),
                None => gfx::text(dc, label, &area, ink, DT_CENTER),
            }
            pushed.push((area, kind));
            *x += width + px(4);
        };
        match mode {
            Bar::Find | Bar::Replace => {
                button("Aa", None, Button::MatchCase, state.find_options.match_case, &mut x);
                button("Whole word", None, Button::WholeWord, state.find_options.whole_word, &mut x);
                button("Previous", Some(gfx::Icon::Up), Button::Previous, false, &mut x);
                button("Next", Some(gfx::Icon::Down), Button::Next, false, &mut x);
                if mode == Bar::Replace {
                    button("Replace", None, Button::ReplaceOne, false, &mut x);
                    button("All", None, Button::ReplaceAll, false, &mut x);
                }
                SelectObject(dc, state.fonts.small.into());
                gfx::text(dc, &state.find_result, &RECT { left: x + px(6), right: bar.right - px(48), ..bar }, theme.tertiary, DT_LEFT | DT_END_ELLIPSIS);
                SelectObject(dc, state.fonts.ui.into());
            }
            Bar::GoTo => {
                let lines = state.current().map(doc::line_total).unwrap_or(1);
                SelectObject(dc, state.fonts.small.into());
                gfx::text(dc, &format!("1 to {lines}, then Enter"), &RECT { left: x + px(4), right: bar.right - px(48), ..bar }, theme.tertiary, DT_LEFT);
                SelectObject(dc, state.fonts.ui.into());
            }
            Bar::NewFolder | Bar::RenameFolder(_) => {
                SelectObject(dc, state.fonts.small.into());
                gfx::text(dc, "Enter to save, Esc to cancel", &RECT { left: x + px(4), right: bar.right - px(48), ..bar }, theme.tertiary, DT_LEFT);
                SelectObject(dc, state.fonts.ui.into());
            }
        }
        let mut close_x = bar.right - px(8 + 28);
        button("Close", Some(gfx::Icon::Close), Button::CloseBar, false, &mut close_x);
        state.buttons.extend(pushed);
        SelectObject(dc, previous);
    }
}

/// The strip above a web page that wants its scripts or the internet: what's off, and the button
/// that turns it on.
unsafe fn paint_notice(state: &mut App, dc: HDC, strip: RECT) {
    let theme = state.theme;
    let dpi = state.dpi;
    let px = |v: i32| scale(v, dpi);
    gfx::fill(dc, &strip, theme.background);
    gfx::fill(dc, &RECT { top: strip.bottom - px(1).max(1), ..strip }, theme.divider);
    unsafe {
        let previous = SelectObject(dc, state.fonts.strong.into());
        // Side by side there may not be the room for all of it.
        let roomy = strip.right - strip.left >= px(400);
        let label = if roomy { "Allow for this file" } else { "Allow" };
        let width = gfx::text_width(dc, label) + px(24);
        let button = RECT { left: strip.right - px(8) - width, top: strip.top + px(8), right: strip.right - px(8), bottom: strip.bottom - px(8) };
        let hot = hovering(state.hwnd, &button);
        let fill = if hot { theme.selection.mix(theme.text, 0.08) } else { theme.selection };
        gfx::round_rect(dc, &button, px(RADIUS), fill);
        gfx::text(dc, label, &button, theme.text, DT_CENTER);
        SelectObject(dc, state.fonts.ui.into());
        gfx::text(dc, "Scripts and internet are off", &RECT { left: strip.left + px(14), right: button.left - px(10), ..strip }, theme.secondary, DT_LEFT | DT_END_ELLIPSIS);
        SelectObject(dc, previous);
        state.buttons.push((button, Button::Allow));
    }
}

unsafe fn paint_empty(state: &App, dc: HDC, area: RECT) {
    let theme = state.theme;
    let dpi = state.dpi;
    let px = |v: i32| scale(v, dpi);
    gfx::fill(dc, &area, theme.background);
    let middle = (area.top + area.bottom) / 2;
    unsafe {
        let previous = SelectObject(dc, state.fonts.title.into());
        gfx::text(dc, "Nothing open", &RECT { top: middle - px(78), bottom: middle - px(50), ..area }, theme.text, DT_CENTER);
        let hints = [("Ctrl+N", "New note"), ("Ctrl+Shift+N", "New file"), ("Ctrl+O", "Open a file"), ("Ctrl+P", "Search notes")];
        let centre = (area.left + area.right) / 2;
        for (index, (keys, what)) in hints.iter().enumerate() {
            let y = middle - px(34) + index as i32 * px(28);
            SelectObject(dc, state.fonts.small.into());
            let key_width = gfx::text_width(dc, keys) + px(14);
            let cap = RECT { left: centre - px(8) - key_width, top: y + px(3), right: centre - px(8), bottom: y + px(24) };
            gfx::edged_rect(dc, &cap, px(8), theme.keycap, theme.edge);
            gfx::text(dc, keys, &cap, theme.secondary, DT_CENTER);
            SelectObject(dc, state.fonts.ui.into());
            gfx::text(dc, what, &RECT { left: centre + px(6), top: y, right: area.right, bottom: y + px(27) }, theme.tertiary, DT_LEFT);
        }
        SelectObject(dc, previous);
    }
}

// --- Layout ---------------------------------------------------------------------------------

fn layout(state: &mut App) {
    look_at_wants(state);
    let client = state.client();
    let sidebar = state.sidebar_width();
    let dpi = state.dpi;
    let px = |v: i32| scale(v, dpi);
    if state.page.is_some() {
        // The settings page covers the window: the fields, the document and its preview wait
        // underneath.
        unsafe {
            for hidden in [Some(state.search), Some(state.bar_edit), Some(state.replace_edit), state.current()].into_iter().flatten() {
                let _ = ShowWindow(hidden, SW_HIDE);
            }
        }
        place_preview(state, None);
        invalidate(state.hwnd);
        return;
    }
    unsafe {
        if sidebar > 0 {
            let height = px(20);
            let top = px(HEAD) + (px(SEARCH) - height) / 2;
            let _ = SetWindowPos(state.search, None, px(24), top, sidebar - px(48), height, SWP_NOZORDER | SWP_NOACTIVATE | SWP_SHOWWINDOW);
        } else {
            let _ = ShowWindow(state.search, SW_HIDE);
        }
        let bar_top = state.tabs_height();
        match state.bar {
            Some(mode) => {
                let dc = GetDC(Some(state.hwnd));
                let previous = SelectObject(dc, state.fonts.ui.into());
                let label = match mode {
                    Bar::Find | Bar::Replace => "Find",
                    Bar::GoTo => "Go to line",
                    Bar::NewFolder => "New folder",
                    Bar::RenameFolder(_) => "Rename folder",
                };
                let x = sidebar + px(14) + gfx::text_width(dc, label) + px(10);
                SelectObject(dc, previous);
                ReleaseDC(Some(state.hwnd), dc);
                let width = match mode {
                    Bar::GoTo => 120,
                    _ => 260,
                };
                let height = px(20);
                let top = bar_top + (px(BAR) - height) / 2;
                let _ = SetWindowPos(state.bar_edit, None, x + px(10), top, px(width - 20), height, SWP_NOZORDER | SWP_NOACTIVATE | SWP_SHOWWINDOW);
                if mode == Bar::Replace {
                    let _ = SetWindowPos(state.replace_edit, None, x + px(width + 8 + 10), top, px(200), height, SWP_NOZORDER | SWP_NOACTIVATE | SWP_SHOWWINDOW);
                } else {
                    let _ = ShowWindow(state.replace_edit, SW_HIDE);
                }
            }
            None => {
                let _ = ShowWindow(state.bar_edit, SW_HIDE);
                let _ = ShowWindow(state.replace_edit, SW_HIDE);
            }
        }
        let (text, page) = doc_split(state);
        if let Some(tab) = state.current() {
            match text {
                Some(area) => {
                    let _ = SetWindowPos(tab, None, area.left, area.top, (area.right - area.left).max(1), (area.bottom - area.top).max(1), SWP_NOZORDER | SWP_NOACTIVATE | SWP_SHOWWINDOW);
                }
                // Its preview has the whole place.
                None => {
                    let _ = ShowWindow(tab, SW_HIDE);
                }
            }
        }
        place_preview(state, page);
    }
    clamp_scroll(state);
    invalidate(state.hwnd);
    let _ = client;
}

fn update_title(state: &App) {
    let title = match state.current().and_then(doc::info) {
        Some(info) => format!("{}{} \u{2014} Slate", if info.dirty { "\u{2022} " } else { "" }, info.title),
        None => "Slate".to_string(),
    };
    set_window_text(state.hwnd, &title);
}

// --- Tabs -----------------------------------------------------------------------------------

fn activate(state: &mut App, index: usize) {
    if index >= state.tabs.len() {
        return;
    }
    // Opening or choosing a tab leaves the settings page.
    state.page = None;
    if let Some(old) = state.current() {
        if Some(index) != state.active {
            unsafe {
                let _ = ShowWindow(old, SW_HIDE);
            }
        }
    }
    state.active = Some(index);
    state.peek = false;
    let tab = state.tabs[index];
    layout(state);
    unsafe {
        // The sidebar may have come or gone with the kind of tab.
        let _ = InvalidateRect(Some(state.hwnd), None, false);
    }
    focus_tab(state, tab);
    update_title(state);
    check_disk(state, tab);
    refresh_find(state);
}

// --- Preview --------------------------------------------------------------------------------

/// A tab's file and the kind of preview it can have, if it can have one.
fn previewable(tab: HWND) -> Option<(String, preview::Kind)> {
    let path = doc::file_path(tab)?;
    let kind = preview::kind_of(&path)?;
    Some((path, kind))
}

/// Whether the user lets this tab's web page run its scripts and use the internet.
fn is_allowed(state: &App, tab: HWND) -> bool {
    let allowed = state.allowed.get(&(tab.0 as isize));
    allowed.is_some() && allowed == doc::file_path(tab).as_ref()
}

/// The current tab, if it's showing the preview of a web page.
fn web_page(state: &App) -> Option<HWND> {
    state.current().filter(|&tab| state.previews.contains(&(tab.0 as isize)) && previewable(tab).is_some_and(|(_, kind)| kind == preview::Kind::Html))
}

/// Works out whether the page that's showing wants more than it's allowed.
fn look_at_wants(state: &mut App) {
    let Some(tab) = web_page(state).filter(|&tab| !is_allowed(state, tab)) else { return };
    let (key, edits) = (tab.0 as isize, doc::edits(tab));
    if (state.preview_wants.0, state.preview_wants.1) != (key, edits) {
        state.preview_wants = (key, edits, slate_core::preview::wants_more(&doc::content(tab)));
    }
}

/// Lets the current tab's web page run its scripts and use the internet, or stops it again.
fn toggle_allowed(state: &mut App) {
    let Some(tab) = web_page(state) else { return };
    if is_allowed(state, tab) {
        state.allowed.remove(&(tab.0 as isize));
    } else if let Some(path) = doc::file_path(tab) {
        state.allowed.insert(tab.0 as isize, path);
    }
    state.preview_shown = None;
    layout(state);
    focus_tab(state, tab);
}

/// Where the strip above a web page goes, while it wants more than it's allowed.
fn notice_rect(state: &App) -> Option<RECT> {
    let tab = web_page(state).filter(|&tab| !is_allowed(state, tab))?;
    let (key, _, wants) = state.preview_wants;
    if key != tab.0 as isize || !wants {
        return None;
    }
    let page = doc_halves(state).1?;
    Some(RECT { bottom: (page.top + state.px(BAR)).min(page.bottom), ..page })
}

/// Where the current tab's text and its preview's page go.
fn doc_split(state: &App) -> (Option<RECT>, Option<RECT>) {
    let (text, page) = doc_halves(state);
    let top = notice_rect(state).map(|strip| strip.bottom);
    (text, page.map(|page| RECT { top: top.unwrap_or(page.top), ..page }))
}

/// The room for the current tab's text and for its preview: one, the other, or the two side by side.
fn doc_halves(state: &App) -> (Option<RECT>, Option<RECT>) {
    let area = state.doc_rect();
    let Some(tab) = state.current() else { return (None, None) };
    if !state.previews.contains(&(tab.0 as isize)) || previewable(tab).is_none() {
        return (Some(area), None);
    }
    let width = area.right - area.left;
    // Side by side needs the room for two columns of text.
    if !state.settings.preview_beside || width < state.px(480) {
        return (None, Some(area));
    }
    let middle = area.left + width / 2;
    (Some(RECT { right: middle, ..area }), Some(RECT { left: middle + state.px(1).max(1), ..area }))
}

/// The theme's colours, for the page a Markdown preview is drawn on.
fn look_of(theme: &Theme) -> slate_core::preview::Look {
    let css = |color: Rgb| format!("#{:02x}{:02x}{:02x}", color.0, color.1, color.2);
    slate_core::preview::Look {
        dark: theme.dark,
        background: css(theme.background),
        text: css(theme.body_text),
        strong: css(theme.text),
        muted: css(theme.secondary),
        divider: css(theme.divider),
        edge: css(theme.edge),
        accent: css(theme.accent),
        code: css(theme.code_back()),
        card: css(theme.card),
        selection: css(theme.selection),
    }
}

/// Draws the tab's text as a page, at `rect`.
fn render_preview(state: &mut App, tab: HWND, rect: RECT) {
    let Some((path, kind)) = previewable(tab) else { return };
    let edits = doc::edits(tab);
    let source = preview::Source { tab: tab.0 as isize, path: path.clone(), kind, text: doc::content(tab), allowed: is_allowed(state, tab), look: look_of(&state.theme), background: state.theme.background };
    let fresh = preview::show(state.hwnd, rect, source);
    // A page that's just been loaded starts where the text is, not at the top.
    if fresh && state.settings.preview_scrolls_together {
        preview_follows(tab);
    }
    state.preview_shown = Some(Shown { tab: tab.0 as isize, path, edits });
    state.preview_seen = (edits, 0);
    unsafe {
        SetTimer(Some(state.hwnd), TIMER_PREVIEW, 250, None);
    }
}

/// Scrolls the preview to where the tab's text is.
fn preview_follows(tab: HWND) {
    let (line, through) = doc::scroll_place(tab);
    preview::scroll_to(line, through, doc::line_total(tab));
}

/// The tab whose preview is showing.
fn previewed_tab(state: &App) -> Option<HWND> {
    let shown = state.preview_shown.as_ref()?;
    state.current().filter(|tab| tab.0 as isize == shown.tab)
}

/// The menu for a right click on the preview.
fn preview_menu(state: &mut App, x: i32, y: i32, selection: &str, link: &str) {
    let Some(tab) = previewed_tab(state) else { return };
    let menu = Menu::new();
    if selection.is_empty() {
        menu.disabled(1, "Copy\tCtrl+C");
    } else {
        menu.item(1, "Copy\tCtrl+C", false);
    }
    if !link.is_empty() {
        menu.item(2, "Copy link", false);
    }
    menu.item(3, "Select all\tCtrl+A", false).separator().item(4, "Preview\tCtrl+Shift+V", true);
    if previewable(tab).is_some_and(|(_, kind)| kind == preview::Kind::Html) {
        menu.item(6, "Allow scripts and internet", is_allowed(state, tab)).separator().item(5, "Inspect", false);
    }
    match menu.show(state.hwnd, x, y, Corner::TopLeft) {
        1 => {
            crate::clipboard::write_text(selection);
        }
        2 => {
            crate::clipboard::write_text(link);
        }
        3 => preview::select_all(),
        4 => toggle_preview(state),
        5 => preview::inspect(),
        6 => toggle_allowed(state),
        _ => {}
    }
}

/// Puts the preview where the current tab wants it, or takes it off the screen.
fn place_preview(state: &mut App, rect: Option<RECT>) {
    // An allowed page stops while the window is minimised, and starts again when it's back.
    let stopped = unsafe { IsIconic(state.hwnd).as_bool() } && state.current().is_some_and(|tab| is_allowed(state, tab));
    let rect = rect.filter(|_| !stopped);
    match (rect, state.current()) {
        (Some(rect), Some(tab)) => {
            let showing = state.preview_shown.as_ref().is_some_and(|shown| shown.tab == tab.0 as isize && doc::file_path(tab).as_ref() == Some(&shown.path));
            if showing { preview::place(rect) } else { render_preview(state, tab, rect) }
        }
        _ => {
            state.preview_shown = None;
            if preview::showing() {
                preview::hide();
            }
            unsafe {
                let _ = KillTimer(Some(state.hwnd), TIMER_PREVIEW);
            }
        }
    }
}

/// Brings the preview up to date once the text has stopped changing, or after a second of
/// typing that hasn't.
fn preview_tick(state: &mut App) {
    let Some(shown) = state.preview_shown.clone() else { return };
    let Some(tab) = state.current().filter(|tab| tab.0 as isize == shown.tab) else { return };
    if previewable(tab).map(|(path, _)| path).as_ref() != Some(&shown.path) {
        // Saved under another name: another page, or a file with no page at all.
        layout(state);
        return;
    }
    let edits = doc::edits(tab);
    if edits == shown.edits {
        return;
    }
    let (seen, waited) = state.preview_seen;
    if edits != seen && waited < 3 {
        state.preview_seen = (edits, waited + 1);
        return;
    }
    let noticed = notice_rect(state).is_some();
    look_at_wants(state);
    if notice_rect(state).is_some() != noticed {
        layout(state);
    }
    if let (_, Some(rect)) = doc_split(state) {
        render_preview(state, tab, rect);
    }
}

fn toggle_preview(state: &mut App) {
    let Some(tab) = state.current().filter(|&tab| previewable(tab).is_some()) else { return };
    let key = tab.0 as isize;
    if !state.previews.remove(&key) {
        state.previews.insert(key);
    }
    drop_unused_preview(state);
    layout(state);
    focus_tab(state, tab);
}

/// Closes the preview's browser once no tab shows one: it's a lot to keep around unused.
fn drop_unused_preview(state: &mut App) {
    state.previews.retain(|key| state.tabs.iter().any(|tab| tab.0 as isize == *key));
    if state.previews.is_empty() {
        state.preview_shown = None;
        preview::close();
    }
}

/// Gives the keyboard to a tab: to its text, or to its preview when that's all that shows.
fn focus_tab(state: &App, tab: HWND) {
    if state.current() == Some(tab) && doc_split(state).0.is_none() { preview::focus() } else { doc::focus(tab) }
}

/// Does what the preview's page asked for.
fn preview_events(state: &mut App) {
    for event in preview::events() {
        match event {
            preview::Event::Open(path) => {
                open_path(state, &path, false);
            }
            preview::Event::Browse(address) => open_url(&address),
            preview::Event::Key { vk, ctrl, shift, system } => {
                shortcut(state, vk, system, ctrl, shift, system);
            }
            preview::Event::Scrolled { line, through } => {
                if let Some(tab) = previewed_tab(state).filter(|_| state.settings.preview_scrolls_together) {
                    doc::scroll_to(tab, line, through);
                }
            }
            preview::Event::Menu { x, y, selection, link } => preview_menu(state, x, y, &selection, &link),
            preview::Event::Failed => {
                if state.previews.is_empty() {
                    continue;
                }
                state.previews.clear();
                drop_unused_preview(state);
                layout(state);
                if let Some(tab) = state.current() {
                    focus_tab(state, tab);
                }
                tell(state.hwnd, "Slate couldn't open the preview.\n\nIt uses Microsoft Edge WebView2, which is part of Windows 11. It may be missing or turned off on this PC.");
            }
        }
    }
}

fn add_tab(state: &mut App, tab: HWND) {
    let at = state.active.map_or(state.tabs.len(), |i| i + 1);
    state.tabs.insert(at, tab);
    if let Some(active) = state.active {
        if active >= at {
            state.active = Some(active + 1);
        }
    }
    activate(state, at);
}

fn find_tab(state: &App, test: impl Fn(HWND) -> bool) -> Option<usize> {
    state.tabs.iter().position(|&tab| test(tab))
}

fn new_note(state: &mut App) {
    let folder = match state.scope {
        Scope::Folder(id) => Some(id),
        _ => None,
    };
    let Some(store) = state.store.as_ref() else { return };
    let Ok(id) = store.create_note("", folder) else {
        tell(state.hwnd, "Couldn't make a note: the notes database can't be written to.");
        return;
    };
    state.fresh.insert(id);
    if state.scope == Scope::Trash || state.scope == Scope::Pinned {
        state.scope = Scope::All;
    }
    if let Some(tab) = doc::create(state.hwnd, &state.context(), Kind::Note { id }, Content::Empty) {
        add_tab(state, tab);
    }
    refresh_notes(state);
}

fn open_note(state: &mut App, id: i64) -> Option<HWND> {
    if let Some(index) = find_tab(state, |tab| doc::note_id(tab) == Some(id)) {
        activate(state, index);
        return state.current();
    }
    // The saver may not have got to it yet. It's asked first: once it has nothing, the database
    // has the newest text.
    let waiting = state.saver.queue.waiting(id);
    let stored = state.store.as_ref()?.note_body(id);
    let body = match (waiting, stored) {
        (Some(waiting), Ok(Some(_)) | Err(_)) => waiting.to_string(),
        (_, stored) => stored.ok()??,
    };
    let tab = doc::create(state.hwnd, &state.context(), Kind::Note { id }, Content::Note(&body))?;
    add_tab(state, tab);
    Some(tab)
}

fn new_file(state: &mut App) -> Option<HWND> {
    state.untitled += 1;
    let tab = doc::create(state.hwnd, &state.context(), Kind::File { path: None }, Content::Empty)?;
    add_tab(state, tab);
    Some(tab)
}

const LARGEST_FILE: u64 = 512 * 1024 * 1024;

/// Opens a file in a tab, or goes to its tab if it's open already.
fn open_path(state: &mut App, path: &str, quiet: bool) -> Option<HWND> {
    let path = std::fs::canonicalize(path).map(|p| util::plain_path(&p.to_string_lossy())).unwrap_or_else(|_| path.to_string());
    if let Some(index) = find_tab(state, |tab| doc::file_path(tab).is_some_and(|p| p.eq_ignore_ascii_case(&path))) {
        activate(state, index);
        return state.current();
    }
    let meta = std::fs::metadata(&path).ok();
    match meta {
        None => {
            if !quiet {
                tell(state.hwnd, &format!("Couldn't open {}: it isn't there any more.", path));
            }
            return None;
        }
        Some(meta) if meta.is_dir() => return None,
        Some(meta) if meta.len() > LARGEST_FILE => {
            tell(state.hwnd, &format!("{} is too big to open here ({} MB).", util::file_name(&path), meta.len() / (1024 * 1024)));
            return None;
        }
        _ => {}
    }
    let started = std::time::Instant::now();
    let stamp = doc::file_stamp(&path);
    let bytes = match std::fs::read(&path) {
        Ok(bytes) => bytes,
        Err(error) => {
            if !quiet {
                tell(state.hwnd, &format!("Couldn't open {}.\n\n{error}", util::file_name(&path)));
            }
            return None;
        }
    };
    let decoded = text_file::decode(&bytes);
    drop(bytes);
    if decoded.looks_binary && !quiet {
        let question = format!("{} doesn't look like text. Open it anyway?\n\nSaving it from here could damage it.", util::file_name(&path));
        if !crate::dialog::confirm(state.hwnd, &question, "Open anyway", "Cancel", true) {
            return None;
        }
    }
    let tab = doc::create(state.hwnd, &state.context(), Kind::File { path: Some(path.clone()) }, Content::File(decoded, stamp))?;
    util::trace(&format!("opened {} in {:.1} ms", util::file_name(&path), started.elapsed().as_secs_f64() * 1000.0));
    add_tab(state, tab);
    state.settings.remember_file(&path);
    Some(tab)
}

fn ask_open(state: &mut App) {
    let folder = state.current().and_then(doc::file_path).and_then(|p| std::path::Path::new(&p).parent().map(|d| d.to_string_lossy().into_owned()));
    for path in crate::files::ask_open(state.hwnd, folder.as_deref()) {
        open_path(state, &path, false);
    }
    state.save_settings();
}

/// Saves a tab. Returns false if it wasn't saved, such as when the dialog was cancelled.
fn save_tab(state: &mut App, index: usize, save_as: bool) -> bool {
    let Some(&tab) = state.tabs.get(index) else { return false };
    if doc::note_id(tab).is_some() {
        doc::flush_note(tab);
        if !save_as {
            return true;
        }
        // "Save as" on a note writes a copy of it to a Markdown file. The note stays a note.
        let title = doc::info(tab).map(|i| i.title).unwrap_or_default();
        let name = format!("{}.md", safe_file_name(&title));
        let Some(path) = crate::files::ask_save(state.hwnd, &name, None) else { return false };
        let bytes = text_file::encode(&doc::content(tab), Encoding::Utf8, LineEnding::NATIVE).unwrap_or_default();
        return match crate::files::write_replacing(&path, &bytes) {
            Ok(()) => true,
            Err(error) => {
                tell(state.hwnd, &format!("Couldn't export the note.\n\n{error}"));
                false
            }
        };
    }
    // Changed by another program since it was read: that's asked about first.
    if !save_as && doc::file_path(tab).is_some() {
        if let Some(done) = settle_disk(state, tab) {
            return done;
        }
    }
    let mut path = if save_as || doc::file_path(tab).is_none() {
        let name = doc::file_path(tab).map(|p| util::file_name(&p)).unwrap_or_else(|| "Untitled.txt".to_string());
        let folder = doc::file_path(tab).and_then(|p| std::path::Path::new(&p).parent().map(|d| d.to_string_lossy().into_owned()));
        match crate::files::ask_save(state.hwnd, &name, folder.as_deref()) {
            Some(path) => Some(path),
            None => return false,
        }
    } else {
        None
    };
    let mut agreed = false;
    loop {
        match doc::save_file(tab, path.as_deref(), agreed) {
            Ok(()) => {
                if let Some(saved) = doc::file_path(tab) {
                    state.settings.remember_file(&saved);
                }
                // Under another name it's another page.
                if !is_allowed(state, tab) {
                    state.allowed.remove(&(tab.0 as isize));
                }
                forget_backup(state, tab);
                invalidate(state.hwnd);
                update_title(state);
                return true;
            }
            Err(SaveError::NeedsPath) => match crate::files::ask_save(state.hwnd, "Untitled.txt", None) {
                Some(chosen) => path = Some(chosen),
                None => return false,
            },
            Err(SaveError::Unencodable { character, line }) => {
                let question = format!("Line {line} has \u{201C}{character}\u{201D}, which Windows-1252 can't hold.\n\nSave the file as UTF-8 instead?");
                if !crate::dialog::confirm(state.hwnd, &question, "Save as UTF-8", "Cancel", false) {
                    return false;
                }
                // It may have changed while the question was up.
                if path.is_none() {
                    if let Some(done) = settle_disk(state, tab) {
                        return done;
                    }
                }
                doc::set_encoding(tab, Encoding::Utf8);
            }
            Err(SaveError::Unread) => {
                let question = "Save over text Slate couldn't read?\n\nSome of this file's characters weren't read properly, and saving would lose them for good. To get them back, cancel, click the encoding at the bottom right and reopen the file with another one.";
                if !crate::dialog::confirm(state.hwnd, question, "Save anyway", "Cancel", true) {
                    return false;
                }
                // It may have changed while the question was up.
                if path.is_none() {
                    if let Some(done) = settle_disk(state, tab) {
                        return done;
                    }
                }
                agreed = true;
            }
            Err(SaveError::Io(error)) => {
                tell(state.hwnd, &format!("Couldn't save the file.\n\n{error}"));
                return false;
            }
        }
    }
}

/// Looks at a tab's file before saving over it. Returns nothing if saving can go ahead, or
/// whether the tab counts as saved if it can't.
fn settle_disk(state: &mut App, tab: HWND) -> Option<bool> {
    let mut looked = check_disk(state, tab);
    // It may have changed again while the question was up. That's asked about once more and no
    // further, so a file that's written to all the time can still be saved.
    if looked == Looked::Kept && state.tabs.contains(&tab) {
        looked = check_disk(state, tab);
    }
    match looked {
        Looked::Kept => (!state.tabs.contains(&tab)).then_some(false),
        // There's nothing left to save.
        Looked::Reloaded => Some(true),
        Looked::Cancelled => Some(false),
        Looked::Unreadable => {
            tell(state.hwnd, "The file wasn't saved.\n\nAnother program changed it, and it can't be read just now. Try again, or use Save as.");
            Some(false)
        }
    }
}

fn safe_file_name(title: &str) -> String {
    let cleaned: String = title.chars().map(|c| if r#"<>:"/\|?*"#.contains(c) || c.is_control() { ' ' } else { c }).collect();
    let trimmed = cleaned.trim().trim_end_matches('.').chars().take(80).collect::<String>();
    if trimmed.is_empty() { "Note".into() } else { trimmed }
}

fn session_entry(state: &App, tab: HWND) -> Option<SessionTab> {
    let caret = doc::caret(tab);
    if let Some(id) = doc::note_id(tab) {
        // A new note that's still empty goes when Slate does.
        let kept = !state.fresh.contains(&id) || !doc::content(tab).trim().is_empty();
        return kept.then_some(SessionTab::Note { id, caret });
    }
    let backup = state.backups.get(&(tab.0 as isize)).map(|(_, name)| name.clone());
    match (doc::file_path(tab), backup) {
        (Some(path), backup) => Some(SessionTab::File { path, caret, backup, stamp: doc::stamp(tab), unread: doc::is_unread(tab) }),
        (None, Some(backup)) => Some(SessionTab::Draft { backup, caret, title: String::new() }),
        (None, None) => None,
    }
}

/// Closes a tab, asking first about unsaved changes when `ask`. Returns false if it stayed.
fn close_tab(state: &mut App, index: usize, ask: bool) -> bool {
    let Some(&tab) = state.tabs.get(index) else { return false };
    if let Some(id) = doc::note_id(tab) {
        doc::flush_note(tab);
        if state.fresh.contains(&id) && doc::content(tab).trim().is_empty() {
            if let Some(store) = state.store.as_ref() {
                let _ = store.delete_if_empty(id);
            }
        } else {
            state.closed.push(SessionTab::Note { id, caret: doc::caret(tab) });
        }
    } else {
        let unsaved = doc::is_dirty(tab) && !(doc::file_path(tab).is_none() && doc::content(tab).is_empty());
        if ask && unsaved {
            let name = doc::info(tab).map(|i| i.title).unwrap_or_default();
            let title = format!("Save changes to {name}?");
            let choice = |label, result| crate::dialog::Choice { label, result };
            let answer = crate::dialog::ask(
                state.hwnd,
                &crate::dialog::Spec {
                    title: &title,
                    body: "If you don't save, your changes will be lost.",
                    choices: vec![choice("Save", IDYES), choice("Don't save", IDNO), choice("Cancel", IDCANCEL)],
                    default: 0,
                    escape: IDCANCEL,
                    danger: false,
                },
            );
            // The file may have changed on disk while the question was up: ask about that before
            // saving over it.
            // Reloading leaves nothing to save; cancelling that question keeps the tab open.
            if answer == IDYES && matches!(check_disk(state, tab), Looked::Cancelled | Looked::Unreadable) {
                return false;
            }
            // Tabs may have moved while the question was up.
            let Some(index) = state.tabs.iter().position(|t| *t == tab) else { return false };
            if answer == IDCANCEL || (answer == IDYES && doc::is_dirty(tab) && !save_tab(state, index, false)) {
                return false;
            }
        }
        if let Some(path) = doc::file_path(tab) {
            state.closed.push(SessionTab::File { path, caret: doc::caret(tab), backup: None, stamp: None, unread: false });
        }
        forget_backup(state, tab);
    }
    let Some(index) = state.tabs.iter().position(|t| *t == tab) else { return true };
    state.tabs.remove(index);
    state.allowed.remove(&(tab.0 as isize));
    unsafe {
        let _ = DestroyWindow(tab);
    }
    if state.previews.contains(&(tab.0 as isize)) {
        drop_unused_preview(state);
    }
    state.active = match state.active {
        _ if state.tabs.is_empty() => None,
        Some(active) if active > index => Some(active - 1),
        Some(active) if active == index => Some(index.min(state.tabs.len() - 1)),
        other => other,
    };
    match state.active {
        Some(active) => {
            state.active = None;
            activate(state, active);
        }
        None => {
            close_bar(state);
            unsafe {
                let _ = SetFocus(Some(state.search));
            }
        }
    }
    refresh_notes(state);
    update_title(state);
    layout(state);
    true
}

fn reopen_closed(state: &mut App) {
    while let Some(entry) = state.closed.pop() {
        let opened = match entry {
            SessionTab::Note { id, caret } => open_note(state, id).map(|tab| (tab, caret)),
            SessionTab::File { path, caret, .. } => open_path(state, &path, true).map(|tab| (tab, caret)),
            SessionTab::Draft { .. } => None,
        };
        if let Some((tab, caret)) = opened {
            doc::set_caret(tab, caret);
            return;
        }
    }
}

fn next_tab(state: &mut App, step: isize) {
    if state.tabs.is_empty() {
        return;
    }
    let count = state.tabs.len() as isize;
    let at = state.active.unwrap_or(0) as isize;
    activate(state, ((at + step).rem_euclid(count)) as usize);
}

// --- Files on disk --------------------------------------------------------------------------

/// What came of looking at a tab's file on disk.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Looked {
    /// The text here stays as it is, whether or not the file changed.
    Kept,
    /// The text here is now the file's.
    Reloaded,
    /// The question was cancelled (Escape, or quitting), and will be asked again.
    Cancelled,
    /// The file changed, and couldn't be read.
    Unreadable,
}

/// Takes in a file that changed on disk, asking first if there are unsaved changes here.
fn check_disk(state: &mut App, tab: HWND) -> Looked {
    let mut looked = Looked::Kept;
    // Looked at now, so a check waiting for a dialog to close doesn't ask a second time.
    settle_disk_waiting(tab);
    match doc::check_disk(tab) {
        Disk::Same => {}
        Disk::Changed => {
            if !doc::is_dirty(tab) {
                looked = if doc::reload(tab) { Looked::Reloaded } else { Looked::Unreadable };
            } else {
                let name = doc::info(tab).map(|i| i.title).unwrap_or_default();
                let title = format!("{name} was changed by another program.");
                let choice = |label, result| crate::dialog::Choice { label, result };
                // It may change again while the question is up.
                let seen = doc::file_path(tab).and_then(|path| doc::file_stamp(&path));
                let answer = crate::dialog::ask(
                    state.hwnd,
                    &crate::dialog::Spec {
                        title: &title,
                        body: "Reload it and lose your changes here?",
                        choices: vec![choice("Reload", IDYES), choice("Keep my changes", IDNO)],
                        default: 1,
                        escape: IDCANCEL,
                        danger: true,
                    },
                );
                // Coming back to Slate while this was up queued the same question: it's answered.
                settle_disk_waiting(tab);
                match answer {
                    IDYES => looked = if doc::reload(tab) { Looked::Reloaded } else { Looked::Unreadable },
                    IDNO => doc::accept_disk(tab, seen),
                    _ => looked = Looked::Cancelled,
                }
            }
            invalidate(state.hwnd);
        }
        Disk::Gone => {
            // Kept open with its text, marked unsaved, so saving puts it back.
            doc::accept_disk(tab, None);
            doc::mark_changed(tab);
            invalidate(state.hwnd);
        }
    }
    looked
}

fn backup_name(state: &App, tab: HWND) -> String {
    if let Some((_, name)) = state.backups.get(&(tab.0 as isize)) {
        return name.clone();
    }
    // Windows uses both numbers again, and an older backup may still be there.
    let dir = state.backups_dir();
    let names = (0u32..).map(|n| format!("{}-{}-{n}.txt", std::process::id(), tab.0 as isize));
    names.into_iter().find(|name| !dir.join(name).exists()).unwrap_or_default()
}

/// Writes unsaved files to the backups folder, so nothing's lost if Slate or Windows stops.
/// Returns false if any couldn't be written.
fn back_up(state: &mut App) -> bool {
    let dir = state.backups_dir();
    let mut safe = true;
    for &tab in &state.tabs.clone() {
        if doc::note_id(tab).is_some() {
            continue;
        }
        if !doc::is_dirty(tab) {
            forget_backup(state, tab);
            continue;
        }
        let edits = doc::edits(tab);
        if state.backups.get(&(tab.0 as isize)).is_some_and(|(done, name)| *done == edits && dir.join(name).exists()) {
            continue;
        }
        let text = doc::content(tab);
        if doc::file_path(tab).is_none() && text.is_empty() {
            continue;
        }
        let name = backup_name(state, tab);
        let _ = std::fs::create_dir_all(&dir);
        if util::write_atomic(&dir.join(&name), text.as_bytes()).is_ok() {
            state.backups.insert(tab.0 as isize, (edits, name));
        } else {
            safe = false;
        }
    }
    safe
}

fn forget_backup(state: &mut App, tab: HWND) {
    if let Some((_, name)) = state.backups.remove(&(tab.0 as isize)) {
        util::discard_backup(&state.backups_dir().join(name));
    }
}

/// Backs up unsaved files and notes which tabs are open. Returns false if a backup failed.
fn save_session(state: &mut App) -> bool {
    if !state.restored {
        return true;
    }
    let safe = back_up(state);
    let tabs: Vec<SessionTab> = state.tabs.iter().filter_map(|&tab| session_entry(state, tab)).collect();
    // The active tab, counted among the tabs that are kept.
    let active = state.active.map(|a| state.tabs[..a].iter().filter(|&&t| session_entry(state, t).is_some()).count()).unwrap_or(0);
    state.settings.session = Session { tabs, active };
    let mut placement = WINDOWPLACEMENT { length: std::mem::size_of::<WINDOWPLACEMENT>() as u32, ..Default::default() };
    if unsafe { GetWindowPlacement(state.hwnd, &mut placement) }.is_ok() {
        let r = placement.rcNormalPosition;
        state.settings.window = Some(WindowPlace { x: r.left, y: r.top, width: r.right - r.left, height: r.bottom - r.top, maximized: placement.showCmd == SW_SHOWMAXIMIZED.0 as u32 });
    }
    state.save_settings();
    safe
}

/// Saves every note, backs up every unsaved file and remembers the tabs, so closing never asks.
/// Returns false if there's text that couldn't be put anywhere, which closing would lose. It takes little longer than `limit`: Windows gives a program five seconds when signing out.
fn save_everything(state: &mut App, limit: std::time::Duration) -> bool {
    for &tab in &state.tabs {
        doc::flush_note(tab);
    }
    // Notes first: a big file's backup may be what fills the disk.
    let settled = state.saver.settle(limit);
    // Written even if nothing changed: the file may have gone since.
    state.settings_written.borrow_mut().clear();
    let backed_up = save_session(state);
    // Closing a tab or saving its file removes its backup. Any other is somebody's text, and
    // comes back next time.
    settled && backed_up
}

/// The last thing before Slate ends, once it's certain that it will.
fn finish(state: &mut App) {
    if !state.saver.finish() {
        // The database is stuck, and would keep Slate waiting too.
        return;
    }
    for &tab in &state.tabs {
        let Some(id) = doc::note_id(tab).filter(|id| state.fresh.contains(id)) else { continue };
        if doc::content(tab).trim().is_empty() {
            // A database that's busy would keep Slate waiting for each of them.
            if state.store.as_ref().is_none_or(|store| store.delete_if_empty(id).is_err()) {
                return;
            }
        }
    }
}

fn restore_session(state: &mut App) {
    let session = std::mem::take(&mut state.settings.session);
    let dir = state.backups_dir();
    let mut opened = Vec::new();
    for entry in &session.tabs {
        let tab = match entry {
            SessionTab::Note { id, caret } => open_note(state, *id).map(|t| (t, *caret)),
            SessionTab::File { path, caret, backup, stamp, unread } => {
                let saved = backup.as_ref().and_then(|name| util::read_backup(&dir.join(name)).map(|text| (name.clone(), text)));
                let tab = open_path(state, path, true).or_else(|| {
                    // The file's gone, but its unsaved text isn't.
                    saved.as_ref()?;
                    let tab = doc::create(state.hwnd, &state.context(), Kind::File { path: Some(path.clone()) }, Content::Empty)?;
                    add_tab(state, tab);
                    Some(tab)
                });
                if let (Some(tab), Some((name, text))) = (tab, saved) {
                    doc::restore_unsaved(tab, &text);
                    if let Some(stamp) = stamp {
                        doc::set_stamp(tab, *stamp);
                    }
                    if *unread {
                        doc::set_unread(tab);
                    }
                    state.backups.insert(tab.0 as isize, (u64::MAX, name));
                }
                tab.map(|t| (t, *caret))
            }
            SessionTab::Draft { backup, caret, .. } => {
                let Some(text) = util::read_backup(&dir.join(backup)) else { continue };
                let tab = new_file(state);
                if let Some(tab) = tab {
                    doc::restore_unsaved(tab, &text);
                    state.backups.insert(tab.0 as isize, (u64::MAX, backup.clone()));
                }
                tab.map(|t| (t, *caret))
            }
        };
        if let Some(tab) = tab {
            opened.push(tab);
        }
    }
    for &(tab, caret) in &opened {
        doc::set_caret(tab, caret);
    }
    if let Some(index) = opened.get(session.active).and_then(|(tab, _)| state.tabs.iter().position(|t| t == tab)) {
        activate(state, index);
    }
}

/// Brings back every backup the session didn't mention. The text of a note that couldn't be saved
/// becomes a note of its own, beside the older one. Anything else opens as a draft: an unsaved
/// file from a crash, or all of them when the settings were damaged.
fn rescue_backups(state: &mut App) {
    let dir = state.backups_dir();
    let Ok(entries) = std::fs::read_dir(&dir) else { return };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if !name.ends_with(".txt") || state.backups.values().any(|(_, known)| *known == name) {
            continue;
        }
        let Some(text) = util::read_backup(&entry.path()) else { continue };
        if text.is_empty() {
            let _ = std::fs::remove_file(entry.path());
            continue;
        }
        if let Some(rest) = name.strip_prefix(NOTE_BACKUP) {
            let id = rest.split('-').next().and_then(|id| id.parse::<i64>().ok());
            let note = state.store.as_ref().and_then(|store| {
                // The save may have worked just before Slate was stopped.
                let saved = id.is_some_and(|id| store.note_body(id).is_ok_and(|body| body.as_deref() == Some(text.as_str())));
                if saved {
                    return Some(None);
                }
                // On the disk before the file goes, or a power cut could take both.
                store.flush_every_save().ok()?;
                store.create_note(&text, None).ok().map(Some)
            });
            if let Some(made) = note {
                util::discard_backup(&entry.path());
                if let Some(id) = made {
                    open_note(state, id);
                    refresh_notes(state);
                }
                continue;
            }
        }
        if let Some(tab) = new_file(state) {
            doc::restore_unsaved(tab, &text);
            state.backups.insert(tab.0 as isize, (u64::MAX, name));
        }
    }
}

// --- Find bar -------------------------------------------------------------------------------

fn open_bar(state: &mut App, mode: Bar) {
    if matches!(mode, Bar::Find | Bar::Replace | Bar::GoTo) && state.current().is_none() {
        return;
    }
    let was = state.bar;
    state.bar = Some(mode);
    match mode {
        Bar::Find | Bar::Replace => {
            if !matches!(was, Some(Bar::Find | Bar::Replace)) {
                set_window_text(state.bar_edit, "");
            }
            if let Some(word) = state.current().and_then(doc::selected_word) {
                set_window_text(state.bar_edit, &word);
            }
        }
        Bar::RenameFolder(id) => {
            let name = state.folders.iter().find(|f| f.id == id).map(|f| f.name.clone()).unwrap_or_default();
            set_window_text(state.bar_edit, &name);
        }
        Bar::GoTo | Bar::NewFolder => set_window_text(state.bar_edit, ""),
    }
    layout(state);
    unsafe {
        let _ = SetFocus(Some(state.bar_edit));
        SendMessageW(state.bar_edit, EM_SETSEL, Some(WPARAM(0)), Some(LPARAM(-1)));
    }
    refresh_find(state);
}

fn close_bar(state: &mut App) {
    if state.bar.take().is_some() {
        state.find_result.clear();
        layout(state);
        if let Some(tab) = state.current() {
            focus_tab(state, tab);
        }
    }
}

fn refresh_find(state: &mut App) {
    if !matches!(state.bar, Some(Bar::Find | Bar::Replace)) {
        return;
    }
    let query = window_text(state.bar_edit);
    state.find_result = match state.current() {
        Some(tab) if !query.is_empty() => match doc::count_matches(tab, &query, state.find_options) {
            0 => "No results".into(),
            1 => "1 result".into(),
            count => format!("{count} results"),
        },
        _ => String::new(),
    };
    invalidate(state.hwnd);
}

fn find_step(state: &mut App, forward: bool) {
    let Some(tab) = state.current() else { return };
    let query = window_text(state.bar_edit);
    if query.is_empty() {
        open_bar(state, Bar::Find);
        return;
    }
    state.find_result = match doc::find(tab, &query, state.find_options, forward) {
        Some((index, count)) => format!("{index} of {count}"),
        None => "No results".into(),
    };
    invalidate(state.hwnd);
}

/// Typing in the find field: the first match from where the selection starts.
fn find_as_typed(state: &mut App) {
    let Some(tab) = state.current() else { return };
    let query = window_text(state.bar_edit);
    if let Some(edit) = doc::edit_of(tab) {
        unsafe {
            let mut range = windows::Win32::UI::Controls::RichEdit::CHARRANGE::default();
            SendMessageW(edit, windows::Win32::UI::Controls::RichEdit::EM_EXGETSEL, None, Some(LPARAM(&mut range as *mut _ as isize)));
            range.cpMax = range.cpMin;
            SendMessageW(edit, windows::Win32::UI::Controls::RichEdit::EM_EXSETSEL, None, Some(LPARAM(&range as *const _ as isize)));
        }
    }
    if query.is_empty() {
        state.find_result.clear();
        invalidate(state.hwnd);
        return;
    }
    find_step(state, true);
}

fn bar_submit(state: &mut App, shift: bool) {
    let text = window_text(state.bar_edit);
    match state.bar {
        Some(Bar::Find) => find_step(state, !shift),
        Some(Bar::Replace) => {
            if shift {
                find_step(state, false);
            } else {
                replace_one(state);
            }
        }
        Some(Bar::GoTo) => {
            if let (Some(tab), Ok(line)) = (state.current(), text.trim().parse::<usize>()) {
                close_bar(state);
                doc::go_to_line(tab, line.max(1));
            }
        }
        Some(Bar::NewFolder) => {
            let name = text.trim().to_string();
            if !name.is_empty() {
                if let Some(id) = state.store.as_ref().and_then(|s| s.create_folder(&name).ok()) {
                    state.scope = Scope::Folder(id);
                }
            }
            close_bar(state);
            refresh_notes(state);
        }
        Some(Bar::RenameFolder(id)) => {
            let name = text.trim().to_string();
            if !name.is_empty() {
                if let Some(store) = state.store.as_ref() {
                    let _ = store.rename_folder(id, &name);
                }
            }
            close_bar(state);
            refresh_notes(state);
        }
        None => {}
    }
}

fn replace_one(state: &mut App) {
    let Some(tab) = state.current() else { return };
    let query = window_text(state.bar_edit);
    let with = window_text(state.replace_edit);
    state.find_result = match doc::replace_next(tab, &query, &with, state.find_options) {
        Some((index, count)) => format!("{index} of {count}"),
        None => "No results".into(),
    };
    invalidate(state.hwnd);
}

fn replace_all(state: &mut App) {
    let Some(tab) = state.current() else { return };
    let query = window_text(state.bar_edit);
    let with = window_text(state.replace_edit);
    let count = doc::replace_all(tab, &query, &with, state.find_options);
    state.find_result = format!("Replaced {count}");
    invalidate(state.hwnd);
}

fn press(state: &mut App, button: Button) {
    match button {
        Button::NewNote => new_note(state),
        // A click on the button while its menu is open closes it, and has just done so.
        Button::Menu if crate::menu::just_dismissed() => {}
        Button::Menu => {
            let rect = state.buttons.iter().find(|(_, b)| *b == Button::Menu).map(|(r, _)| *r).unwrap_or_default();
            main_menu(state, rect.right, rect.bottom);
        }
        Button::Update => install_update(state),
        Button::Preview => toggle_preview(state),
        Button::Allow => toggle_allowed(state),
        Button::MatchCase => {
            state.find_options.match_case = !state.find_options.match_case;
            refresh_find(state);
        }
        Button::WholeWord => {
            state.find_options.whole_word = !state.find_options.whole_word;
            refresh_find(state);
        }
        Button::Previous => find_step(state, false),
        Button::Next => find_step(state, true),
        Button::ReplaceOne => replace_one(state),
        Button::ReplaceAll => replace_all(state),
        Button::CloseBar => close_bar(state),
    }
}

// --- Menus ----------------------------------------------------------------------------------

mod cmd {
    pub const NEW_NOTE: usize = 1;
    pub const NEW_FILE: usize = 2;
    pub const OPEN: usize = 3;
    pub const SAVE: usize = 4;
    pub const SAVE_AS: usize = 5;
    pub const CLOSE_TAB: usize = 6;
    pub const FIND: usize = 7;
    pub const REPLACE: usize = 8;
    pub const GO_TO: usize = 9;
    pub const THEME_SYSTEM: usize = 10;
    pub const THEME_LIGHT: usize = 11;
    pub const THEME_DARK: usize = 12;
    pub const SIDEBAR: usize = 13;
    pub const FOCUS: usize = 14;
    pub const WRAP_NOTES: usize = 15;
    pub const WRAP_FILES: usize = 16;
    pub const LINE_NUMBERS: usize = 17;
    pub const FORMAT: usize = 18;
    pub const VIM: usize = 19;
    pub const SPACES: usize = 20;
    pub const SORT_MODIFIED: usize = 21;
    pub const SORT_CREATED: usize = 22;
    pub const SORT_TITLE: usize = 23;
    pub const IMPORT_ORBIT: usize = 24;
    pub const DATA_FOLDER: usize = 25;
    pub const SOURCE: usize = 26;
    pub const QUIT: usize = 27;
    pub const REOPEN: usize = 28;
    pub const EMPTY_TRASH: usize = 29;
    pub const DEFAULT_APP: usize = 30;
    pub const SMOOTH: usize = 31;
    pub const UPDATE: usize = 32;
    pub const AUTO_UPDATE: usize = 33;
    pub const SIGN_IN: usize = 34;
    pub const PREVIEW: usize = 35;
    pub const PREVIEW_BESIDE: usize = 36;
    pub const PREVIEW_SCROLL: usize = 37;
    pub const SETTINGS: usize = 38;
    pub const SIDEBAR_FILES: usize = 39;
    pub const DARK_FILE_ICONS: usize = 40;
    pub const PREVIEW_ALLOW: usize = 41;
    pub const RECENT: usize = 1000;
    pub const NOTE_SIZE: usize = 3000;
    pub const CODE_SIZE: usize = 3100;
    pub const TAB_SIZE: usize = 3200;
}

fn main_menu(state: &mut App, x: i32, y: i32) {
    let s = &state.settings;
    let has_tab = state.current().is_some();
    let menu = Menu::new();
    menu.item(cmd::NEW_NOTE, "New note\tCtrl+N", false).item(cmd::NEW_FILE, "New file\tCtrl+Shift+N", false).item(cmd::OPEN, "Open file\u{2026}\tCtrl+O", false);
    let recent = Menu::new();
    if s.recent_files.is_empty() {
        recent.disabled(0, "Nothing yet");
    }
    for (index, path) in s.recent_files.iter().enumerate() {
        // The name, then where it is, cut short from the front if it's long.
        let folder = std::path::Path::new(path).parent().map(|p| p.to_string_lossy().into_owned()).unwrap_or_default();
        let count = folder.chars().count();
        let folder = if count > 44 { format!("\u{2026}{}", folder.chars().skip(count - 43).collect::<String>()) } else { folder };
        recent.item(cmd::RECENT + index, &format!("{}\t{folder}", util::file_name(path)), false);
    }
    menu.submenu("Open recent", recent);
    if has_tab {
        menu.item(cmd::SAVE, "Save\tCtrl+S", false).item(cmd::SAVE_AS, "Save as\u{2026}\tCtrl+Shift+S", false).item(cmd::CLOSE_TAB, "Close tab\tCtrl+W", false);
    }
    menu.item(cmd::REOPEN, "Reopen closed tab\tCtrl+Shift+T", false).separator();
    if has_tab {
        menu.item(cmd::FIND, "Find\tCtrl+F", false).item(cmd::REPLACE, "Replace\tCtrl+H", false).item(cmd::GO_TO, "Go to line\tCtrl+G", false).separator();
    }
    // Quick switches for what changes from moment to moment. Everything else is in Settings.
    let view = Menu::new();
    if let Some(tab) = state.current().filter(|&tab| previewable(tab).is_some()) {
        view.item(cmd::PREVIEW, "Preview\tCtrl+Shift+V", state.previews.contains(&(tab.0 as isize)))
            .item(cmd::PREVIEW_BESIDE, "Preview beside the text", s.preview_beside)
            .item(cmd::PREVIEW_SCROLL, "Scroll the text and preview together", s.preview_scrolls_together);
        if web_page(state).is_some() {
            view.item(cmd::PREVIEW_ALLOW, "Allow this page scripts and internet", is_allowed(state, tab));
        }
        view.separator();
    }
    let prose = state.current().is_some_and(is_prose);
    view.item(cmd::SIDEBAR, "Sidebar\tCtrl+\\", state.sidebar_on())
        .item(cmd::FOCUS, "Distraction-free\tF11", state.focus_mode)
        .separator()
        .item(if prose { cmd::WRAP_NOTES } else { cmd::WRAP_FILES }, "Wrap long lines\tAlt+Z", if prose { s.word_wrap_notes } else { s.word_wrap_files })
        .item(cmd::LINE_NUMBERS, "Line numbers", s.line_numbers);
    menu.submenu("View", view);
    let sort = Menu::new();
    sort.item(cmd::SORT_MODIFIED, "Last changed", s.sort == NoteSort::Modified).item(cmd::SORT_CREATED, "Created", s.sort == NoteSort::Created).item(cmd::SORT_TITLE, "Title", s.sort == NoteSort::Title);
    menu.submenu("Sort notes by", sort);
    menu.separator();
    if let Some(label) = update::menu_label() {
        menu.item(cmd::UPDATE, &label, false);
    }
    menu.item(cmd::SETTINGS, "Settings\tCtrl+,", false).separator().item(cmd::QUIT, "Quit\tCtrl+Q", false);
    let chosen = menu.show(state.hwnd, x, y, Corner::TopRight);
    drop(menu);
    command(state, chosen);
}

/// Notes and Markdown files, which wrap by the notes' setting rather than the files'.
fn is_prose(tab: HWND) -> bool {
    doc::note_id(tab).is_some() || doc::file_path(tab).is_some_and(|p| Language::for_name(&p) == Language::Markdown)
}

fn open_url(url: &str) {
    let url = wide(url);
    unsafe {
        ShellExecuteW(None, w!("open"), PCWSTR(url.as_ptr()), None, None, SW_SHOWNORMAL);
    }
}

/// The "Update" button: installs the downloaded version after a word, or, for a copy that can't
/// install it, opens its release page.
fn install_update(state: &mut App) {
    match update::phase() {
        update::Phase::Ready(version) => {
            let ask = format!("Install Slate {version} now?\n\nSlate closes and opens again by itself, with your notes and tabs as they were.");
            if !crate::dialog::confirm(state.hwnd, &ask, "Install and restart", "Not now", false) {
                return;
            }
            match update::install() {
                // Closing saves every note and backs up unsaved files, as it always does.
                Ok(()) => unsafe {
                    let _ = PostMessageW(Some(state.hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
                },
                Err(error) => {
                    tell(state.hwnd, &format!("Couldn't update Slate.\n\n{error}"));
                }
            }
        }
        update::Phase::Available(version) => {
            let ask = format!("Slate {version} is out.\n\nThis copy can't install it itself. Open its page on GitHub to download it?");
            if crate::dialog::confirm(state.hwnd, &ask, "Open download page", "Not now", false) {
                open_url(&update::page());
            }
        }
        _ => {}
    }
}

fn change_settings(state: &mut App, change: impl FnOnce(&mut Settings)) {
    change(&mut state.settings);
    for &tab in &state.tabs {
        doc::apply_settings(tab, &state.settings);
    }
    state.save_settings();
    layout(state);
}

fn command(state: &mut App, id: usize) {
    match id {
        cmd::NEW_NOTE => new_note(state),
        cmd::NEW_FILE => {
            new_file(state);
        }
        cmd::OPEN => ask_open(state),
        cmd::SAVE | cmd::SAVE_AS => {
            if let Some(active) = state.active {
                save_tab(state, active, id == cmd::SAVE_AS);
            }
        }
        cmd::CLOSE_TAB => {
            if let Some(active) = state.active {
                close_tab(state, active, true);
            }
        }
        cmd::REOPEN => reopen_closed(state),
        cmd::FIND => open_bar(state, Bar::Find),
        cmd::REPLACE => open_bar(state, Bar::Replace),
        cmd::GO_TO => open_bar(state, Bar::GoTo),
        cmd::THEME_SYSTEM | cmd::THEME_LIGHT | cmd::THEME_DARK => {
            state.settings.theme = match id {
                cmd::THEME_LIGHT => ThemeChoice::Light,
                cmd::THEME_DARK => ThemeChoice::Dark,
                _ => ThemeChoice::System,
            };
            state.save_settings();
            apply_theme(state);
        }
        cmd::SIDEBAR => {
            let on = !state.sidebar_on();
            state.peek = false;
            if state.file_in_front() {
                state.settings.sidebar_with_files = on;
            } else {
                state.settings.sidebar_visible = on;
            }
            if on {
                state.focus_mode = false;
                doc::set_status_hidden(false);
            }
            state.save_settings();
            layout(state);
            for &tab in &state.tabs {
                unsafe {
                    let _ = InvalidateRect(Some(tab), None, false);
                }
            }
        }
        cmd::FOCUS => toggle_focus(state),
        cmd::PREVIEW => toggle_preview(state),
        cmd::PREVIEW_ALLOW => toggle_allowed(state),
        cmd::PREVIEW_BESIDE => {
            state.settings.preview_beside = !state.settings.preview_beside;
            state.save_settings();
            // Choosing where it goes turns it on, too, unless it's chosen in Settings.
            if let Some(tab) = state.current().filter(|&tab| state.page.is_none() && previewable(tab).is_some()) {
                state.previews.insert(tab.0 as isize);
                layout(state);
                focus_tab(state, tab);
            }
        }
        cmd::PREVIEW_SCROLL => {
            state.settings.preview_scrolls_together = !state.settings.preview_scrolls_together;
            state.save_settings();
            // Turned on, the two line up straight away.
            if let Some(tab) = previewed_tab(state).filter(|_| state.settings.preview_scrolls_together) {
                preview_follows(tab);
            }
        }
        cmd::WRAP_NOTES => change_settings(state, |s| s.word_wrap_notes = !s.word_wrap_notes),
        cmd::WRAP_FILES => change_settings(state, |s| s.word_wrap_files = !s.word_wrap_files),
        cmd::LINE_NUMBERS => change_settings(state, |s| s.line_numbers = !s.line_numbers),
        cmd::SMOOTH => change_settings(state, |s| s.smooth_scrolling = !s.smooth_scrolling),
        cmd::DARK_FILE_ICONS => {
            state.settings.dark_file_icons = !state.settings.dark_file_icons;
            state.save_settings();
            file_icon::apply(state.settings.dark_file_icons);
        }
        cmd::AUTO_UPDATE => {
            state.settings.check_updates = !state.settings.check_updates;
            state.save_settings();
        }
        cmd::SIGN_IN => {
            if !startup::set(!startup::enabled()) {
                tell(state.hwnd, "Windows didn't let Slate change whether it starts when you sign in.");
            }
        }
        cmd::UPDATE => match update::phase() {
            update::Phase::Ready(_) | update::Phase::Available(_) => install_update(state),
            _ => update::check_now(),
        },
        cmd::FORMAT => change_settings(state, |s| s.format_as_you_type = !s.format_as_you_type),
        cmd::VIM => change_settings(state, |s| s.vim = !s.vim),
        cmd::SPACES => change_settings(state, |s| s.insert_spaces = !s.insert_spaces),
        cmd::SORT_MODIFIED | cmd::SORT_CREATED | cmd::SORT_TITLE => {
            state.settings.sort = match id {
                cmd::SORT_CREATED => NoteSort::Created,
                cmd::SORT_TITLE => NoteSort::Title,
                _ => NoteSort::Modified,
            };
            state.save_settings();
            refresh_notes(state);
        }
        cmd::IMPORT_ORBIT => import_orbit(state, true),
        cmd::DEFAULT_APP => unsafe {
            // Windows keeps the choice of default app to the user: this opens Slate's page in
            // Settings → Default apps, which lists the file types the installer offered it for.
            ShellExecuteW(None, w!("open"), w!("ms-settings:defaultapps?registeredAppUser=Slate"), None, None, SW_SHOWNORMAL);
        },
        cmd::DATA_FOLDER => {
            let path = wide(&state.dir.to_string_lossy());
            unsafe {
                ShellExecuteW(None, w!("open"), PCWSTR(path.as_ptr()), None, None, SW_SHOWNORMAL);
            }
        }
        cmd::SOURCE => open_url(page::SOURCE),
        cmd::SETTINGS => page::open(state),
        cmd::SIDEBAR_FILES => {
            state.settings.sidebar_with_files = !state.settings.sidebar_with_files;
            state.save_settings();
            layout(state);
        }
        cmd::QUIT => unsafe {
            let _ = PostMessageW(Some(state.hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
        },
        cmd::EMPTY_TRASH => {
            if crate::dialog::confirm(state.hwnd, "Delete every note in the trash for good?", "Empty trash", "Cancel", true) {
                if let Some(store) = state.store.as_ref() {
                    let _ = store.empty_trash();
                }
                refresh_notes(state);
            }
        }
        id if (cmd::RECENT..cmd::RECENT + Settings::MAX_RECENT).contains(&id) => {
            if let Some(path) = state.settings.recent_files.get(id - cmd::RECENT).cloned() {
                if open_path(state, &path, false).is_none() {
                    state.settings.recent_files.retain(|p| *p != path);
                }
                state.save_settings();
            }
        }
        id if (cmd::NOTE_SIZE..cmd::NOTE_SIZE + Settings::NOTE_SIZES.len()).contains(&id) => {
            let size = Settings::NOTE_SIZES[id - cmd::NOTE_SIZE];
            change_settings(state, |s| s.note_text_size = size);
        }
        id if (cmd::CODE_SIZE..cmd::CODE_SIZE + Settings::CODE_SIZES.len()).contains(&id) => {
            let size = Settings::CODE_SIZES[id - cmd::CODE_SIZE];
            change_settings(state, |s| s.code_text_size = size);
        }
        id if (cmd::TAB_SIZE..cmd::TAB_SIZE + Settings::TAB_SIZES.len()).contains(&id) => {
            let size = Settings::TAB_SIZES[id - cmd::TAB_SIZE];
            change_settings(state, |s| s.tab_size = size);
        }
        _ => {}
    }
}

fn toggle_focus(state: &mut App) {
    state.focus_mode = !state.focus_mode;
    doc::set_status_hidden(state.focus_mode);
    layout(state);
    for &tab in &state.tabs {
        // The status bar comes and goes, so the text's area changes.
        let mut rect = RECT::default();
        unsafe {
            let _ = GetClientRect(tab, &mut rect);
            SendMessageW(tab, WM_SIZE, Some(WPARAM(0)), Some(LPARAM(((rect.bottom as isize) << 16) | rect.right as isize)));
        }
    }
    if let Some(tab) = state.current() {
        focus_tab(state, tab);
    }
}

fn note_menu(state: &mut App, note: NoteSummary, x: i32, y: i32) {
    const OPEN: usize = 1;
    const PIN: usize = 2;
    const DUPLICATE: usize = 3;
    const EXPORT: usize = 4;
    const TRASH: usize = 5;
    const RESTORE: usize = 6;
    const DELETE: usize = 7;
    const UNFILED: usize = 8;
    const FOLDER: usize = 100;
    let menu = Menu::new();
    let in_trash = state.scope == Scope::Trash && state.query().trim().is_empty();
    if in_trash {
        menu.item(RESTORE, "Restore", false).separator().item(DELETE, "Delete for good", false);
    } else {
        menu.item(OPEN, "Open", false).item(PIN, if note.pinned { "Unpin" } else { "Pin to the top" }, false).item(DUPLICATE, "Duplicate", false);
        let folders = Menu::new();
        folders.item(UNFILED, "No folder", note.folder_id.is_none());
        if !state.folders.is_empty() {
            folders.separator();
        }
        for (index, folder) in state.folders.iter().enumerate() {
            folders.item(FOLDER + index, &folder.name, note.folder_id == Some(folder.id));
        }
        menu.submenu("Move to folder", folders).item(EXPORT, "Export as Markdown\u{2026}", false).separator().item(TRASH, "Move to trash", false);
    }
    let chosen = menu.show(state.hwnd, x, y, Corner::TopLeft);
    drop(menu);
    let Some(store) = state.store.as_ref() else { return };
    match chosen {
        OPEN => {
            open_note(state, note.id);
        }
        PIN => {
            let _ = store.set_pinned(note.id, !note.pinned);
        }
        DUPLICATE => {
            if let Some(tab) = find_tab(state, |tab| doc::note_id(tab) == Some(note.id)).and_then(|index| state.tabs.get(index)) {
                doc::flush_note(*tab);
            }
            state.saver.catch_up(std::time::Duration::from_secs(2));
            if state.saver.queue.waiting(note.id).is_some() {
                tell(state.hwnd, "Couldn't duplicate the note.\n\nIts latest changes haven't been saved yet.");
            } else if let Ok(Some(copy)) = store.duplicate_note(note.id) {
                refresh_notes(state);
                open_note(state, copy);
            }
        }
        EXPORT => {
            if let Some(tab) = open_note(state, note.id) {
                if let Some(index) = state.tabs.iter().position(|t| *t == tab) {
                    save_tab(state, index, true);
                }
            }
        }
        TRASH => {
            if let Some(index) = find_tab(state, |tab| doc::note_id(tab) == Some(note.id)) {
                close_tab(state, index, false);
            }
            if let Some(store) = state.store.as_ref() {
                let _ = store.trash_note(note.id);
            }
        }
        RESTORE => {
            let _ = store.restore_note(note.id);
        }
        DELETE => {
            if crate::dialog::confirm(state.hwnd, &format!("Delete \u{201C}{}\u{201D} for good?", note.title), "Delete", "Cancel", true) {
                if let Some(store) = state.store.as_ref() {
                    let _ = store.delete_note(note.id);
                }
            }
        }
        UNFILED => {
            let _ = store.move_note(note.id, None);
        }
        id if id >= FOLDER => {
            if let Some(folder) = state.folders.get(id - FOLDER) {
                let _ = store.move_note(note.id, Some(folder.id));
            }
        }
        _ => {}
    }
    refresh_notes(state);
}

fn folder_menu(state: &mut App, id: i64, x: i32, y: i32) {
    let menu = Menu::new();
    menu.item(1, "Rename\u{2026}", false).item(2, "Delete folder", false);
    let chosen = menu.show(state.hwnd, x, y, Corner::TopLeft);
    drop(menu);
    match chosen {
        1 => open_bar(state, Bar::RenameFolder(id)),
        2 => {
            let name = state.folders.iter().find(|f| f.id == id).map(|f| f.name.clone()).unwrap_or_default();
            if crate::dialog::confirm(state.hwnd, &format!("Delete the folder \u{201C}{name}\u{201D}?\n\nIts notes are kept, outside any folder."), "Delete folder", "Cancel", false) {
                if let Some(store) = state.store.as_ref() {
                    let _ = store.delete_folder(id);
                }
                if state.scope == Scope::Folder(id) {
                    state.scope = Scope::All;
                }
                refresh_notes(state);
            }
        }
        _ => {}
    }
}

fn tab_menu(state: &mut App, index: usize, x: i32, y: i32) {
    let Some(&tab) = state.tabs.get(index) else { return };
    let path = doc::file_path(tab);
    let menu = Menu::new();
    menu.item(1, "Close", false).item(2, "Close other tabs", false);
    if path.is_some() {
        menu.separator().item(3, "Copy path", false).item(4, "Show in File Explorer", false);
    }
    let chosen = menu.show(state.hwnd, x, y, Corner::TopLeft);
    drop(menu);
    match chosen {
        1 => {
            close_tab(state, index, true);
        }
        2 => {
            let others: Vec<HWND> = state.tabs.iter().copied().filter(|t| *t != tab).collect();
            for other in others {
                if let Some(at) = state.tabs.iter().position(|t| *t == other) {
                    if !close_tab(state, at, true) {
                        break;
                    }
                }
            }
        }
        3 => {
            if let Some(path) = path {
                crate::clipboard::write_text(&path);
            }
        }
        4 => {
            if let Some(path) = path {
                let arguments = wide(&format!("/select,\"{path}\""));
                let explorer = wide(&util::explorer());
                unsafe {
                    ShellExecuteW(None, w!("open"), PCWSTR(explorer.as_ptr()), PCWSTR(arguments.as_ptr()), None, SW_SHOWNORMAL);
                }
            }
        }
        _ => {}
    }
}

/// Copies Orbit's notes into a folder called "Orbit". Orbit's own database is only read.
fn import_orbit(state: &mut App, asked: bool) {
    let Some(path) = util::orbit_database() else { return };
    if !asked {
        let question = "Orbit has notes on this PC. Copy them into Slate?\n\nThey go in a folder called Orbit. Orbit keeps its own notes as they are, and the two don't sync.";
        if !crate::dialog::confirm(state.hwnd, question, "Copy notes", "Not now", false) {
            return;
        }
    }
    let Some(store) = state.store.as_ref() else { return };
    let text = match store.import_orbit(&path, "Orbit") {
        Ok(imported) if imported.added == 0 && imported.skipped > 0 => "Orbit's notes are already here.".to_string(),
        Ok(imported) if imported.added == 0 => "Orbit has no notes to copy.".to_string(),
        Ok(imported) => format!("Copied {} note{} from Orbit into the Orbit folder.", imported.added, if imported.added == 1 { "" } else { "s" }),
        Err(error) => format!("Couldn't read Orbit's notes.\n\n{error}"),
    };
    refresh_notes(state);
    if asked || !text.starts_with("Copied") {
        tell(state.hwnd, &text);
    }
}

// --- Keyboard -------------------------------------------------------------------------------

/// Slate's own shortcuts, looked at before any window gets the key. Returns true if taken.
pub fn translate(msg: &MSG) -> bool {
    if msg.message != WM_KEYDOWN && msg.message != WM_SYSKEYDOWN {
        return false;
    }
    let Some(state) = app() else { return false };
    shortcut(state, msg.wParam.0 as u16, msg.message == WM_SYSKEYDOWN, key_held(VK_CONTROL), key_held(VK_SHIFT), key_held(VK_MENU))
}

/// One of Slate's shortcuts, by its key and what was held with it. `system` is a key pressed with
/// Alt. Returns true if it was one.
fn shortcut(state: &mut App, vk: u16, system: bool, control: bool, shift: bool, alt: bool) -> bool {
    let key = VIRTUAL_KEY(vk);
    let ctrl = control && !alt;
    // A modal dialog or menu of ours is up: leave keys to it.
    let focus = unsafe { GetFocus() };
    let in_doc = state.current().and_then(doc::edit_of).is_some_and(|edit| edit == focus);
    if in_doc && ctrl && !shift && state.current().is_some_and(|tab| doc::vim_wants(tab, vk)) {
        return false;
    }
    if system {
        if alt && !control && vk == 0x5A {
            if state.current().is_some_and(is_prose) {
                command(state, cmd::WRAP_NOTES);
            } else {
                command(state, cmd::WRAP_FILES);
            }
            return true;
        }
        return false;
    }
    if state.page.is_some() && focus == state.hwnd {
        if page::key(state, key, ctrl, shift) {
            return true;
        }
        // Any other shortcut leaves the page first, then does what it does.
        if ctrl || matches!(key, VK_F3 | VK_F11) {
            page::close(state);
        }
    }
    let taken = match (ctrl, shift, key) {
        (true, false, VK_OEM_COMMA) => command_then(state, cmd::SETTINGS),
        (true, false, _) if vk == 0x4E => command_then(state, cmd::NEW_NOTE),
        (true, true, _) if vk == 0x4E => command_then(state, cmd::NEW_FILE),
        (true, false, _) if vk == 0x4F => command_then(state, cmd::OPEN),
        (true, false, _) if vk == 0x53 => command_then(state, cmd::SAVE),
        (true, true, _) if vk == 0x53 => command_then(state, cmd::SAVE_AS),
        (true, false, _) if vk == 0x57 => command_then(state, cmd::CLOSE_TAB),
        (true, _, VK_F4) => command_then(state, cmd::CLOSE_TAB),
        (true, true, _) if vk == 0x54 => command_then(state, cmd::REOPEN),
        (true, true, _) if vk == 0x56 && state.current().is_some_and(|tab| previewable(tab).is_some()) => command_then(state, cmd::PREVIEW),
        (true, _, VK_TAB) => {
            next_tab(state, if shift { -1 } else { 1 });
            true
        }
        (true, false, VK_PRIOR) | (true, false, VK_NEXT) => {
            next_tab(state, if key == VK_PRIOR { -1 } else { 1 });
            true
        }
        (true, false, _) if vk == 0x46 => command_then(state, cmd::FIND),
        (true, false, _) if vk == 0x48 => command_then(state, cmd::REPLACE),
        (true, false, _) if vk == 0x47 => command_then(state, cmd::GO_TO),
        (true, _, VK_OEM_5) => command_then(state, cmd::SIDEBAR),
        (true, false, _) if vk == 0x50 => {
            if !state.sidebar_on() {
                state.focus_mode = false;
                doc::set_status_hidden(false);
                if state.file_in_front() {
                    state.peek = true;
                } else {
                    state.settings.sidebar_visible = true;
                }
                layout(state);
                unsafe {
                    let _ = InvalidateRect(Some(state.hwnd), None, false);
                }
            }
            unsafe {
                let _ = SetFocus(Some(state.search));
                SendMessageW(state.search, EM_SETSEL, Some(WPARAM(0)), Some(LPARAM(-1)));
            }
            true
        }
        (true, false, _) if vk == 0x51 => command_then(state, cmd::QUIT),
        (false, _, VK_F3) => {
            find_step(state, !shift);
            true
        }
        (false, false, VK_F11) => command_then(state, cmd::FOCUS),
        (false, false, VK_ESCAPE) if state.bar.is_some() && !in_doc => {
            close_bar(state);
            true
        }
        _ => false,
    };
    taken
}

fn command_then(state: &mut App, id: usize) -> bool {
    command(state, id);
    true
}

/// The search field and the find bar's fields: Enter, Esc, arrows and Tab mean something here.
unsafe extern "system" fn field_proc(hwnd: HWND, message: u32, wparam: WPARAM, lparam: LPARAM, _id: usize, _data: usize) -> LRESULT {
    unsafe {
        let Some(state) = app() else { return DefSubclassProc(hwnd, message, wparam, lparam) };
        let is_search = hwnd == state.search;
        match message {
            // Slate's menu in place of the one Windows gives a text field.
            WM_CONTEXTMENU => {
                let mut point = POINT { x: util::loword(lparam.0), y: util::hiword(lparam.0) };
                if lparam.0 == -1 {
                    let _ = GetCaretPos(&mut point);
                    point.y += state.px(16);
                } else {
                    let _ = ScreenToClient(hwnd, &mut point);
                }
                let (mut from, mut to) = (0u32, 0u32);
                SendMessageW(hwnd, EM_GETSEL, Some(WPARAM(&mut from as *mut _ as usize)), Some(LPARAM(&mut to as *mut _ as isize)));
                let menu = Menu::new();
                if from != to {
                    menu.item(1, "Cut\tCtrl+X", false).item(2, "Copy\tCtrl+C", false);
                } else {
                    menu.disabled(1, "Cut\tCtrl+X").disabled(2, "Copy\tCtrl+C");
                }
                menu.item(3, "Paste\tCtrl+V", false).separator().item(4, "Select all\tCtrl+A", false);
                match menu.show(hwnd, point.x, point.y, Corner::TopLeft) {
                    1 => {
                        SendMessageW(hwnd, WM_CUT, None, None);
                    }
                    2 => {
                        SendMessageW(hwnd, WM_COPY, None, None);
                    }
                    3 => {
                        SendMessageW(hwnd, WM_PASTE, None, None);
                    }
                    4 => {
                        SendMessageW(hwnd, EM_SETSEL, Some(WPARAM(0)), Some(LPARAM(-1)));
                    }
                    _ => {}
                }
                return LRESULT(0);
            }
            WM_KEYDOWN => {
                let key = VIRTUAL_KEY(wparam.0 as u16);
                let ctrl = key_held(VK_CONTROL);
                if ctrl && wparam.0 == 0x41 {
                    SendMessageW(hwnd, EM_SETSEL, Some(WPARAM(0)), Some(LPARAM(-1)));
                    return LRESULT(0);
                }
                if is_search {
                    match key {
                        VK_DOWN | VK_UP => {
                            if !state.notes.is_empty() {
                                let last = state.notes.len() - 1;
                                state.cursor = Some(match (state.cursor, key) {
                                    (None, _) => 0,
                                    (Some(at), VK_DOWN) => (at + 1).min(last),
                                    (Some(at), _) => at.saturating_sub(1),
                                });
                                scroll_to_cursor(state);
                                invalidate(state.hwnd);
                            }
                            return LRESULT(0);
                        }
                        VK_RETURN => {
                            let pick = state.cursor.or((!state.notes.is_empty()).then_some(0));
                            if let Some(note) = pick.and_then(|i| state.notes.get(i)).map(|n| n.id) {
                                if state.scope == Scope::Trash {
                                    return LRESULT(0);
                                }
                                open_note(state, note);
                            }
                            return LRESULT(0);
                        }
                        VK_ESCAPE => {
                            if window_text(hwnd).is_empty() {
                                if let Some(tab) = state.current() {
                                    focus_tab(state, tab);
                                }
                            } else {
                                set_window_text(hwnd, "");
                            }
                            return LRESULT(0);
                        }
                        _ => {}
                    }
                } else {
                    match key {
                        VK_RETURN => {
                            bar_submit(state, key_held(VK_SHIFT));
                            return LRESULT(0);
                        }
                        VK_ESCAPE => {
                            close_bar(state);
                            return LRESULT(0);
                        }
                        VK_TAB if state.bar == Some(Bar::Replace) => {
                            let other = if hwnd == state.bar_edit { state.replace_edit } else { state.bar_edit };
                            let _ = SetFocus(Some(other));
                            SendMessageW(other, EM_SETSEL, Some(WPARAM(0)), Some(LPARAM(-1)));
                            return LRESULT(0);
                        }
                        _ => {}
                    }
                }
            }
            // Enter, Esc and Tab would beep in a one-line field.
            WM_CHAR if matches!(wparam.0 as u32, 0x0D | 0x1B | 0x09 | 0x01 | 0x7F) => return LRESULT(0),
            _ => {}
        }
        DefSubclassProc(hwnd, message, wparam, lparam)
    }
}

use windows::Win32::UI::Shell::{DefSubclassProc, SetWindowSubclass};

fn make_field(parent: HWND, cue: &str, font: HFONT) -> HWND {
    unsafe {
        let style = WS_CHILD | WS_TABSTOP | WINDOW_STYLE(ES_AUTOHSCROLL as u32);
        let edit = CreateWindowExW(WINDOW_EX_STYLE(0), w!("EDIT"), w!(""), style, 0, 0, 10, 10, Some(parent), None, None, None).unwrap_or_default();
        SendMessageW(edit, WM_SETFONT, Some(WPARAM(font.0 as usize)), Some(LPARAM(0)));
        let cue = wide(cue);
        SendMessageW(edit, EM_SETCUEBANNER, Some(WPARAM(1)), Some(LPARAM(cue.as_ptr() as isize)));
        let _ = SetWindowSubclass(edit, Some(field_proc), 1, 0);
        edit
    }
}

// --- The window procedure -------------------------------------------------------------------

fn mouse_move(state: &mut App, x: i32, y: i32) {
    if state.resizing {
        let width = (x * 96 / state.dpi as i32).clamp(Settings::MIN_SIDEBAR as i32, Settings::MAX_SIDEBAR as i32);
        state.settings.sidebar_width = width as u16;
        layout(state);
        return;
    }
    if state.thumb_grab.is_some() {
        drag_thumb(state, y);
        return;
    }
    if state.page.is_some() {
        page::mouse_move(state, x, y);
        track_leave(state.hwnd);
        return;
    }
    let row = row_at(state, x, y).filter(|i| matches!(state.rows[*i].0, Row::Scope(..) | Row::Folder(..) | Row::NewFolder | Row::Note(_)));
    let tab = state.tab_hits.iter().position(|(area, _)| x >= area.left && x < area.right && y >= area.top && y < area.bottom);
    let inside = |r: &RECT| x >= r.left && x < r.right && y >= r.top && y < r.bottom;
    // Buttons and tabs' close crosses light up too, so they count as what's under the pointer.
    let hot = (state.buttons.iter().position(|(r, _)| inside(r)), tab.filter(|&i| inside(&state.tab_hits[i].1)));
    let over_list = x < state.sidebar_width() && y >= state.list_top();
    if row != state.hover_row || tab != state.hover_tab || hot != state.hover_hot || over_list != state.over_list {
        state.over_list = over_list;
        state.hover_row = row;
        state.hover_tab = tab;
        state.hover_hot = hot;
        invalidate(state.hwnd);
    }
    track_leave(state.hwnd);
}

fn on_sidebar_edge(state: &App, x: i32) -> bool {
    let edge = state.sidebar_width();
    edge > 0 && (x - edge).abs() <= state.px(4)
}

fn click(state: &mut App, x: i32, y: i32) {
    if state.page.is_some() {
        page::click(state, x, y);
        return;
    }
    if let Some((_, button)) = state.buttons.iter().find(|(r, _)| x >= r.left && x < r.right && y >= r.top && y < r.bottom).copied() {
        // The menu opens as the mouse goes down, as menus do. The rest wait for it to come up on
        // them, so a press can still be taken back by moving off.
        if button == Button::Menu {
            press(state, button);
            return;
        }
        state.pressed = Some(button);
        unsafe {
            SetCapture(state.hwnd);
        }
        invalidate(state.hwnd);
        return;
    }
    if on_thumb(state, x, y) {
        state.thumb_grab = list_thumb(state).map(|thumb| y - thumb.top);
        unsafe {
            SetCapture(state.hwnd);
        }
        invalidate(state.hwnd);
        return;
    }
    if on_sidebar_edge(state, x) {
        state.resizing = true;
        unsafe {
            SetCapture(state.hwnd);
        }
        return;
    }
    if let Some(index) = state.tab_hits.iter().position(|(area, _)| x >= area.left && x < area.right && y >= area.top && y < area.bottom) {
        let close = state.tab_hits[index].1;
        if x >= close.left && x < close.right && y >= close.top && y < close.bottom {
            close_tab(state, index, true);
        } else {
            activate(state, index);
        }
        invalidate(state.hwnd);
        return;
    }
    let Some(index) = row_at(state, x, y) else { return };
    match state.rows[index].0.clone() {
        Row::Scope(scope, ..) => {
            state.scope = scope;
            state.scroll = 0;
            set_window_text(state.search, "");
            refresh_notes(state);
        }
        Row::Folder(id, ..) => {
            state.scope = Scope::Folder(id);
            state.scroll = 0;
            set_window_text(state.search, "");
            refresh_notes(state);
        }
        Row::NewFolder => open_bar(state, Bar::NewFolder),
        Row::Note(at) => {
            if let Some(note) = state.notes.get(at).cloned() {
                if state.scope == Scope::Trash && state.query().trim().is_empty() {
                    let mut point = POINT { x, y };
                    unsafe {
                        let _ = ClientToScreen(state.hwnd, &mut point);
                    }
                    note_menu(state, note, x, y);
                } else {
                    state.cursor = Some(at);
                    open_note(state, note.id);
                }
            }
        }
        _ => {}
    }
}

fn right_click(state: &mut App, x: i32, y: i32) {
    if state.page.is_some() {
        return;
    }
    if let Some(index) = state.tab_hits.iter().position(|(area, _)| x >= area.left && x < area.right && y >= area.top && y < area.bottom) {
        tab_menu(state, index, x, y);
        return;
    }
    let Some(index) = row_at(state, x, y) else { return };
    match state.rows[index].0.clone() {
        Row::Note(at) => {
            if let Some(note) = state.notes.get(at).cloned() {
                note_menu(state, note, x, y);
            }
        }
        Row::Folder(id, ..) => folder_menu(state, id, x, y),
        Row::Scope(Scope::Trash, ..) => {
            let menu = Menu::new();
            menu.item(cmd::EMPTY_TRASH, "Empty trash\u{2026}", false);
            let chosen = menu.show(state.hwnd, x, y, Corner::TopLeft);
            drop(menu);
            command(state, chosen);
        }
        _ => {}
    }
}

fn open_dropped(state: &mut App, drop: HDROP) {
    for path in crate::files::dropped(drop) {
        open_path(state, &path, false);
    }
    state.save_settings();
    unsafe {
        let _ = SetForegroundWindow(state.hwnd);
    }
}

unsafe extern "system" fn main_proc(hwnd: HWND, message_id: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    unsafe {
        let Some(state) = (GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut App).as_mut() else {
            return DefWindowProcW(hwnd, message_id, wparam, lparam);
        };
        match message_id {
            WM_PAINT => {
                paint(state);
                LRESULT(0)
            }
            WM_ERASEBKGND => LRESULT(1),
            WM_SIZE => {
                layout(state);
                LRESULT(0)
            }
            WM_GETMINMAXINFO => {
                let info = &mut *(lparam.0 as *mut MINMAXINFO);
                info.ptMinTrackSize = POINT { x: state.px(560), y: state.px(360) };
                LRESULT(0)
            }
            // A menu borrows the keyboard while it's open, and gives it back after.
            WM_SETFOCUS if crate::menu::is_open() => LRESULT(0),
            // The settings page takes keys itself, so it keeps the focus.
            WM_SETFOCUS if state.page.is_some() => LRESULT(0),
            WM_SETFOCUS => {
                match state.current() {
                    Some(tab) => focus_tab(state, tab),
                    None => {
                        let _ = SetFocus(Some(state.search));
                    }
                }
                LRESULT(0)
            }
            WM_MOUSEMOVE => {
                mouse_move(state, util::loword(lparam.0), util::hiword(lparam.0));
                LRESULT(0)
            }
            WM_MOUSELEAVE => {
                state.hover_row = None;
                state.hover_tab = None;
                state.hover_hot = (None, None);
                state.over_list = false;
                page::mouse_leave(state);
                invalidate(hwnd);
                LRESULT(0)
            }
            WM_SETCURSOR => {
                // A click while one of our dialogs is up: point at the dialog, without a ding.
                if crate::dialog::nudge_on_blocked_click(lparam) {
                    return LRESULT(1);
                }
                let mut point = POINT::default();
                let _ = GetCursorPos(&mut point);
                let _ = ScreenToClient(hwnd, &mut point);
                if (lparam.0 & 0xFFFF) as u32 == HTCLIENT && (state.resizing || on_sidebar_edge(state, point.x)) {
                    let _ = SetCursor(LoadCursorW(None, IDC_SIZEWE).ok());
                    return LRESULT(1);
                }
                DefWindowProcW(hwnd, message_id, wparam, lparam)
            }
            WM_LBUTTONDOWN => {
                click(state, util::loword(lparam.0), util::hiword(lparam.0));
                LRESULT(0)
            }
            // The second press of a quick pair: Next, Next steps twice. Other buttons do their
            // thing once.
            WM_LBUTTONDBLCLK => {
                let (x, y) = (util::loword(lparam.0), util::hiword(lparam.0));
                if state.page.is_none() && state.buttons.iter().any(|(r, b)| matches!(b, Button::Previous | Button::Next) && x >= r.left && x < r.right && y >= r.top && y < r.bottom) {
                    click(state, x, y);
                }
                LRESULT(0)
            }
            WM_LBUTTONUP => {
                let pressed = state.pressed.take();
                if state.thumb_grab.take().is_some() || pressed.is_some() {
                    let _ = ReleaseCapture();
                    invalidate(hwnd);
                }
                if state.resizing {
                    state.resizing = false;
                    let _ = ReleaseCapture();
                    state.save_settings();
                }
                if let Some(button) = pressed {
                    let (x, y) = (util::loword(lparam.0), util::hiword(lparam.0));
                    if state.buttons.iter().any(|(r, b)| *b == button && x >= r.left && x < r.right && y >= r.top && y < r.bottom) {
                        press(state, button);
                    }
                }
                LRESULT(0)
            }
            // Something else took the mouse, such as a dialog or Alt+Tab.
            WM_CAPTURECHANGED => {
                state.resizing = false;
                if state.pressed.take().is_some() | state.thumb_grab.take().is_some() {
                    invalidate(hwnd);
                }
                LRESULT(0)
            }
            WM_MBUTTONUP => {
                let (x, y) = (util::loword(lparam.0), util::hiword(lparam.0));
                if state.page.is_some() {
                    return LRESULT(0);
                }
                if let Some(index) = state.tab_hits.iter().position(|(a, _)| x >= a.left && x < a.right && y >= a.top && y < a.bottom) {
                    close_tab(state, index, true);
                }
                LRESULT(0)
            }
            WM_RBUTTONUP => {
                right_click(state, util::loword(lparam.0), util::hiword(lparam.0));
                LRESULT(0)
            }
            WM_MOUSEWHEEL => {
                let mut point = POINT { x: util::loword(lparam.0), y: util::hiword(lparam.0) };
                let _ = ScreenToClient(hwnd, &mut point);
                if state.page.is_some() {
                    page::wheel(state, (wparam.0 >> 16) as i16 as i32);
                } else if point.x < state.sidebar_width() {
                    let delta = (wparam.0 >> 16) as i16 as i32;
                    state.scroll -= delta * state.px(NOTE_ROW) * 3 / 2 / 120;
                    clamp_scroll(state);
                    invalidate(hwnd);
                }
                LRESULT(0)
            }
            WM_COMMAND => {
                let code = (wparam.0 >> 16) as u32;
                let from = HWND(lparam.0 as *mut _);
                // Debug builds take menu commands as messages too, so test scripts can drive them.
                #[cfg(debug_assertions)]
                if code == 0 && lparam.0 == 0 {
                    command(state, wparam.0 & 0xFFFF);
                    return LRESULT(0);
                }
                if code == EN_CHANGE {
                    if from == state.search {
                        state.scroll = 0;
                        state.cursor = (!state.query().trim().is_empty()).then_some(0);
                        refresh_notes(state);
                    } else if from == state.bar_edit && matches!(state.bar, Some(Bar::Find | Bar::Replace)) {
                        find_as_typed(state);
                        refresh_find(state);
                    }
                }
                LRESULT(0)
            }
            WM_CTLCOLOREDIT => {
                let dc = HDC(wparam.0 as *mut _);
                SetTextColor(dc, state.theme.text.colorref());
                SetBkColor(dc, state.theme.field.colorref());
                LRESULT(state.field_brush.0 as isize)
            }
            WM_DROPFILES => {
                open_dropped(state, HDROP(wparam.0 as *mut _));
                LRESULT(0)
            }
            doc::WM_DOC_DROP => {
                open_dropped(state, HDROP(lparam.0 as *mut _));
                LRESULT(0)
            }
            doc::WM_DOC_STATE => {
                if lparam.0 == 0 {
                    invalidate(hwnd);
                    update_title(state);
                } else if lparam.0 == 2 && state.settings.preview_scrolls_together {
                    // The text scrolled: its preview goes with it.
                    if let Some(tab) = previewed_tab(state).filter(|tab| tab.0 as usize == wparam.0) {
                        preview_follows(tab);
                    }
                }
                LRESULT(0)
            }
            doc::WM_DOC_CLOSE => {
                if let Some(index) = state.tabs.iter().position(|t| t.0 as usize == wparam.0) {
                    close_tab(state, index, true);
                }
                LRESULT(0)
            }
            doc::WM_DOC_SAVE => {
                if let Some(index) = state.tabs.iter().position(|t| t.0 as usize == wparam.0) {
                    save_tab(state, index, false);
                }
                LRESULT(0)
            }
            WM_NOTES_CHANGED => {
                // A save that finished means the note isn't empty any more, or is.
                for &tab in &state.tabs {
                    if let Some(id) = doc::note_id(tab) {
                        if state.fresh.contains(&id) && !doc::content(tab).trim().is_empty() {
                            state.fresh.remove(&id);
                        }
                    }
                }
                refresh_notes(state);
                LRESULT(0)
            }
            WM_TIMER if wparam.0 == TIMER_AFTER_DIALOG => {
                // Questions these raise would otherwise be answered as cancelled by the open one.
                if !crate::dialog::is_open() {
                    let _ = KillTimer(Some(hwnd), TIMER_AFTER_DIALOG);
                    // The disk first, while the tab that was in front still is.
                    if let Some(tab) = DISK_WAITING.with(|w| w.take()).map(|t| HWND(t as *mut _))
                        && state.tabs.contains(&tab)
                    {
                        check_disk(state, tab);
                    }
                    let waiting = WAITING.with(|w| std::mem::take(&mut *w.borrow_mut()));
                    for path in &waiting {
                        open_path(state, path, false);
                    }
                    if !waiting.is_empty() {
                        state.save_settings();
                    }
                }
                LRESULT(0)
            }
            WM_TIMER if wparam.0 == TIMER_PREVIEW => {
                preview_tick(state);
                LRESULT(0)
            }
            preview::WM_PREVIEW => {
                preview_events(state);
                LRESULT(0)
            }
            WM_MOVE => {
                preview::window_moved();
                DefWindowProcW(hwnd, message_id, wparam, lparam)
            }
            WM_TIMER if wparam.0 == TIMER_BACKUP => {
                save_session(state);
                LRESULT(0)
            }
            WM_TIMER if wparam.0 == update::TIMER_CHECK => {
                update::on_timer(state.settings.check_updates);
                LRESULT(0)
            }
            update::WM_UPDATE => {
                match update::on_message(lparam) {
                    update::Outcome::Nothing => {}
                    // The settings page shows the answer in place.
                    update::Outcome::Tell(_) if state.page.is_some() => {}
                    update::Outcome::Tell(text) => {
                        tell(hwnd, &text);
                    }
                    update::Outcome::Offer => install_update(state),
                }
                LRESULT(0)
            }
            WM_ACTIVATEAPP => {
                if wparam.0 == 0 {
                    crate::menu::dismiss();
                }
                if wparam.0 != 0 && crate::dialog::is_open() {
                    DISK_WAITING.with(|w| w.set(state.current().map(|t| t.0 as isize)));
                    let _ = SetTimer(Some(hwnd), TIMER_AFTER_DIALOG, 200, None);
                } else if wparam.0 != 0 {
                    if let Some(tab) = state.current() {
                        check_disk(state, tab);
                    }
                }
                LRESULT(0)
            }
            WM_SETTINGCHANGE => {
                let area = if lparam.0 != 0 { PCWSTR(lparam.0 as *const u16).to_string().unwrap_or_default() } else { String::new() };
                // Light or dark, or the Windows accent, changed. The accent counts in every theme.
                if area == "ImmersiveColorSet" {
                    apply_theme(state);
                }
                DefWindowProcW(hwnd, message_id, wparam, lparam)
            }
            WM_SYSCOLORCHANGE => {
                apply_theme(state);
                LRESULT(0)
            }
            WM_DPICHANGED => {
                state.dpi = (wparam.0 & 0xFFFF) as u32;
                state.fonts.free();
                state.fonts = Fonts::new(state.dpi);
                for edit in [state.search, state.bar_edit, state.replace_edit] {
                    SendMessageW(edit, WM_SETFONT, Some(WPARAM(state.fonts.ui.0 as usize)), Some(LPARAM(0)));
                }
                let suggested = &*(lparam.0 as *const RECT);
                let _ = SetWindowPos(hwnd, None, suggested.left, suggested.top, suggested.right - suggested.left, suggested.bottom - suggested.top, SWP_NOZORDER | SWP_NOACTIVATE);
                for &tab in &state.tabs {
                    doc::dpi_changed(tab);
                }
                build_rows(state);
                layout(state);
                LRESULT(0)
            }
            WM_COPYDATA => {
                let data = &*(lparam.0 as *const COPYDATASTRUCT);
                if data.dwData == COPY_OPEN && !data.lpData.is_null() {
                    let units = std::slice::from_raw_parts(data.lpData as *const u16, data.cbData as usize / 2);
                    let text = String::from_utf16_lossy(units);
                    let paths = text.split('\n').filter(|p| !p.is_empty()).map(str::to_string);
                    if crate::dialog::is_open() {
                        // Opening may ask something, which the open dialog would answer as cancelled.
                        WAITING.with(|w| w.borrow_mut().extend(paths));
                        let _ = SetTimer(Some(hwnd), TIMER_AFTER_DIALOG, 200, None);
                    } else {
                        for path in paths {
                            open_path(state, &path, false);
                        }
                        state.save_settings();
                    }
                }
                if IsIconic(hwnd).as_bool() {
                    let _ = ShowWindow(hwnd, SW_RESTORE);
                }
                let _ = SetForegroundWindow(hwnd);
                LRESULT(1)
            }
            WM_APP_QUIT | WM_CLOSE => {
                // A dialog of ours is up, with its caller paused beneath it: answer it as if
                // cancelled, let the caller finish, and quit once that's done.
                if crate::dialog::is_open() || crate::menu::is_open() {
                    crate::dialog::dismiss();
                    crate::menu::dismiss();
                    let _ = PostMessageW(Some(hwnd), message_id, WPARAM(0), LPARAM(0));
                    return LRESULT(0);
                }
                if !save_everything(state, std::time::Duration::from_secs(4)) {
                    let question = "Some of your text couldn't be saved.\n\nThe disk may be full. Slate can stay open while you make room, or while you copy the text somewhere else.";
                    if crate::dialog::confirm(hwnd, question, "Close and lose it", "Keep open", true) {
                        finish(state);
                        let _ = DestroyWindow(hwnd);
                    }
                    return LRESULT(0);
                }
                finish(state);
                let _ = DestroyWindow(hwnd);
                LRESULT(0)
            }
            WM_QUERYENDSESSION => LRESULT(1),
            WM_ENDSESSION => {
                if wparam.0 != 0 {
                    save_everything(state, std::time::Duration::from_millis(1500));
                    finish(state);
                }
                LRESULT(0)
            }
            WM_DESTROY => {
                let _ = KillTimer(Some(hwnd), TIMER_BACKUP);
                let _ = KillTimer(Some(hwnd), TIMER_AFTER_DIALOG);
                let _ = KillTimer(Some(hwnd), TIMER_PREVIEW);
                let _ = KillTimer(Some(hwnd), update::TIMER_CHECK);
                preview::close();
                for &tab in &state.tabs {
                    let _ = DestroyWindow(tab);
                }
                state.tabs.clear();
                state.fonts.free();
                let _ = DeleteObject(state.field_brush.into());
                let pointer = SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0) as *mut App;
                if !pointer.is_null() {
                    drop(Box::from_raw(pointer));
                }
                PostQuitMessage(0);
                LRESULT(0)
            }
            _ => DefWindowProcW(hwnd, message_id, wparam, lparam),
        }
    }
}

/// Where the window opens: where it was, if that's still on a screen.
fn initial_place(settings: &Settings) -> (i32, i32, i32, i32, bool) {
    if let Some(place) = settings.window {
        let rect = RECT { left: place.x, top: place.y, right: place.x + place.width, bottom: place.y + place.height };
        let on_screen = unsafe { !MonitorFromRect(&rect, MONITOR_DEFAULTTONULL).is_invalid() };
        if on_screen && place.width > 200 && place.height > 150 {
            return (place.x, place.y, place.width, place.height, place.maximized);
        }
    }
    (CW_USEDEFAULT, CW_USEDEFAULT, 1180, 780, false)
}

/// The settings, or the defaults and true if there's a file that couldn't be read.
fn read_settings(dir: &std::path::Path) -> (Settings, bool) {
    let path = dir.join("settings.json");
    // Something else may have it open for a moment, such as a virus scanner or a sync program.
    for _ in 0..10 {
        match std::fs::read(&path) {
            Ok(bytes) => {
                let settings = std::str::from_utf8(&bytes).ok().and_then(Settings::read);
                let damaged = settings.is_none();
                return (settings.unwrap_or_default(), damaged);
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return (Settings::default(), false),
            Err(_) => std::thread::sleep(std::time::Duration::from_millis(50)),
        }
    }
    (Settings::default(), true)
}

/// Makes the main window, opens the notes and brings back the last session.
pub fn create(files: &[String], minimized: bool) -> Option<HWND> {
    let started = std::time::Instant::now();
    let dir = util::data_dir();
    let _ = std::fs::create_dir_all(&dir);
    let (settings, unread) = read_settings(&dir);
    let database = dir.join("slate.db");
    let store = Store::open(&database);
    let store_error = store.as_ref().err().map(|e| e.to_string());
    let store = store.ok();
    let theme = Theme::pick(settings.theme);
    set_menu_theme(theme.dark);
    crate::dialog::set_theme(theme);
    crate::menu::set_theme(theme);
    unsafe {
        let instance = GetModuleHandleW(None).ok()?;
        let class = WNDCLASSW {
            lpfnWndProc: Some(main_proc),
            hInstance: instance.into(),
            lpszClassName: CLASS,
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            hIcon: LoadIconW(Some(instance.into()), PCWSTR(std::ptr::without_provenance(1))).unwrap_or_default(),
            style: CS_DBLCLKS,
            ..Default::default()
        };
        RegisterClassW(&class);
        let (x, y, width, height, maximized) = initial_place(&settings);
        let hwnd = CreateWindowExW(WS_EX_ACCEPTFILES, CLASS, w!("Slate"), WS_OVERLAPPEDWINDOW | WS_CLIPCHILDREN, x, y, width, height, None, None, Some(instance.into()), None).ok()?;
        MAIN.store(hwnd.0 as isize, Ordering::Relaxed);
        apply_title_bar(hwnd, &theme);
        let dpi = GetDpiForWindow(hwnd).max(96);
        // A first window opened at the default size is scaled for the screen.
        if settings.window.is_none() {
            let _ = SetWindowPos(hwnd, None, 0, 0, scale(width, dpi), scale(height, dpi), SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE);
        }
        let fonts = Fonts::new(dpi);
        let search = make_field(hwnd, "Search notes   Ctrl+P", fonts.ui);
        let bar_edit = make_field(hwnd, "", fonts.ui);
        let replace_edit = make_field(hwnd, "Replace with", fonts.ui);
        let saver = Saver::start(database, dir.join("backups"), SendHwnd::new(hwnd));
        let state = Box::new(App {
            hwnd,
            dir,
            store,
            saver,
            theme,
            dpi,
            field_brush: CreateSolidBrush(theme.field.colorref()),
            fonts,
            tabs: Vec::new(),
            active: None,
            closed: Vec::new(),
            fresh: HashSet::new(),
            backups: HashMap::new(),
            search,
            scope: Scope::All,
            notes: Vec::new(),
            folders: Vec::new(),
            total: 0,
            rows: Vec::new(),
            scroll: 0,
            hover_row: None,
            cursor: None,
            tab_hits: Vec::new(),
            hover_tab: None,
            hover_hot: (None, None),
            buttons: Vec::new(),
            pressed: None,
            over_list: false,
            thumb_grab: None,
            bar: None,
            bar_edit,
            replace_edit,
            find_options: FindOptions::default(),
            find_result: String::new(),
            focus_mode: false,
            peek: false,
            resizing: false,
            untitled: 0,
            previews: HashSet::new(),
            preview_shown: None,
            preview_seen: (0, 0),
            allowed: HashMap::new(),
            preview_wants: (0, 0, false),
            page: None,
            settings,
            settings_written: Default::default(),
            settings_unread: std::cell::Cell::new(unread),
            restored: false,
        });
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, Box::into_raw(state) as isize);
        let state = app()?;
        DragAcceptFiles(hwnd, true);
        refresh_notes(state);
        layout(state);
        let _ = ShowWindow(hwnd, if minimized { SW_SHOWMINNOACTIVE } else if maximized { SW_SHOWMAXIMIZED } else { SW_SHOWNORMAL });
        let _ = UpdateWindow(hwnd);
        util::trace(&format!("window shown {:.1} ms after start of create", started.elapsed().as_secs_f64() * 1000.0));
        if let Some(error) = store_error {
            tell(hwnd, &format!("Slate couldn't open its notes, so notes are unavailable for now. Files still work.\n\n{error}"));
        }
        restore_session(state);
        rescue_backups(state);
        state.restored = true;
        for file in files {
            open_path(state, file, false);
        }
        if state.tabs.is_empty() {
            let _ = SetFocus(Some(state.search));
        }
        layout(state);
        util::trace(&format!("session restored {:.1} ms after start of create", started.elapsed().as_secs_f64() * 1000.0));
        // Housekeeping nobody's waiting to see, once the window is up.
        if let Some(store) = state.store.as_ref() {
            let _ = store.purge_trash(slate_data::TRASH_DAYS);
        }
        // Setup writes the light icon, so after an update this puts the chosen one back.
        file_icon::apply(state.settings.dark_file_icons);
        if !state.settings.offered_orbit_import && util::orbit_database().is_some() && state.store.is_some() {
            state.settings.offered_orbit_import = true;
            state.save_settings();
            import_orbit(state, false);
        }
        let _ = SetTimer(Some(hwnd), TIMER_BACKUP, BACKUP_MS, None);
        update::start(hwnd);
        Some(hwnd)
    }
}
