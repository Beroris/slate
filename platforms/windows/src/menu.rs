//! Slate's own pop-up menus, drawn in its colours and font, to the design Bero View's use. Each
//! level (the menu and any submenu open from it) is a small window of its own, so a menu can reach
//! past the edge of Slate's window like any other. Windows rounds the corners and adds the shadow.
//!
//! While a menu is open, `show` runs its own message loop, as Windows' menus do: it holds the
//! mouse, reads the keyboard, and returns once something is picked or the menu is dismissed.
//! In High Contrast the menu is Windows' own, which follows the user's colours.

use crate::gfx::{self, Icon};
use crate::theme::Theme;
use crate::util::{scale, wide};
use std::cell::{Cell, RefCell};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Dwm::{DWMWA_BORDER_COLOR, DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND, DwmSetWindowAttribute};
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::SystemInformation::GetTickCount;
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{PCWSTR, w};

enum Entry {
    Item { id: usize, label: String, key: String, checked: bool, enabled: bool },
    Sub { label: String, entries: Vec<Entry> },
    /// A quiet line naming the items under it.
    Heading(String),
    Separator,
}

impl Entry {
    fn selectable(&self) -> bool {
        match self {
            Entry::Item { enabled, .. } => *enabled,
            Entry::Sub { .. } => true,
            Entry::Heading(_) | Entry::Separator => false,
        }
    }

    fn label(&self) -> &str {
        match self {
            Entry::Item { label, .. } | Entry::Sub { label, .. } | Entry::Heading(label) => label,
            Entry::Separator => "",
        }
    }
}

/// Which corner of the menu sits on the point it's shown at.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Corner {
    TopLeft,
    TopRight,
    BottomRight,
}

/// A menu being put together. Ids are whatever the caller wants back from `show`; 0 means
/// nothing was picked.
pub struct Menu {
    entries: RefCell<Vec<Entry>>,
}

impl Menu {
    pub fn new() -> Menu {
        Menu { entries: RefCell::new(Vec::new()) }
    }

    /// An item. A tab in `label` separates the name from what's shown at the right: a shortcut,
    /// or a word more about it.
    pub fn item(&self, id: usize, label: &str, checked: bool) -> &Self {
        self.add(id, label, checked, true)
    }

    pub fn disabled(&self, id: usize, label: &str) -> &Self {
        self.add(id, label, false, false)
    }

    fn add(&self, id: usize, label: &str, checked: bool, enabled: bool) -> &Self {
        let (label, key) = label.split_once('\t').unwrap_or((label, ""));
        self.entries.borrow_mut().push(Entry::Item { id, label: label.to_string(), key: key.to_string(), checked, enabled });
        self
    }

    pub fn heading(&self, label: &str) -> &Self {
        self.entries.borrow_mut().push(Entry::Heading(label.to_string()));
        self
    }

    pub fn separator(&self) -> &Self {
        self.entries.borrow_mut().push(Entry::Separator);
        self
    }

    pub fn submenu(&self, label: &str, sub: Menu) -> &Self {
        self.entries.borrow_mut().push(Entry::Sub { label: label.to_string(), entries: sub.entries.into_inner() });
        self
    }

    /// Shows the menu at a point in `owner`, waits, and returns what was picked, or 0.
    pub fn show(&self, owner: HWND, x: i32, y: i32, corner: Corner) -> usize {
        let entries = self.entries.borrow();
        let mut point = POINT { x, y };
        unsafe {
            let _ = ClientToScreen(owner, &mut point);
        }
        let theme = theme();
        if theme.high_contrast {
            return native(&entries, owner, point, corner);
        }
        if entries.is_empty() || is_open() {
            return 0;
        }
        register();
        let dpi = unsafe { GetDpiForWindow(owner) }.max(96);
        let face = gfx::ui_face();
        let fonts = Fonts { label: gfx::create_font(face, scale(13, dpi), 400), key: gfx::create_font(face, scale(12, dpi), 400), heading: gfx::create_font(face, scale(12, dpi), 500) };
        let mut popup = Popup { root: &entries, owner, theme, dpi, fonts, levels: Vec::new(), outside: None, pointer: None, by_key: false };
        CANCEL.with(|c| c.set(false));
        ROOT.with(|r| r.set(-1));
        // Keys come to this thread only while one of its windows has the keyboard: a preview's
        // page is another process.
        let borrowed = unsafe { GetFocus() }.is_invalid();
        if borrowed {
            unsafe {
                let _ = SetFocus(Some(owner));
            }
        }
        let picked = if popup.open(Vec::new(), point, corner, None).is_some() { popup.run() } else { 0 };
        popup.levels.clear();
        ROOT.with(|r| r.set(0));
        unsafe {
            let _ = ReleaseCapture();
            for font in [popup.fonts.label, popup.fonts.key, popup.fonts.heading] {
                let _ = DeleteObject(font.into());
            }
            if borrowed && GetFocus() == owner {
                // Hand the keyboard back to wherever the owner keeps it.
                SendMessageW(owner, WM_SETFOCUS, None, None);
            }
        }
        if let Some((message, wparam, at)) = popup.outside {
            pass_on(owner, message, wparam, at);
        }
        picked
    }
}

thread_local! {
    static THEME: Cell<Option<Theme>> = const { Cell::new(None) };
    /// The first level's window while a menu is up; -1 while it's opening, or Windows' own is up.
    static ROOT: Cell<isize> = const { Cell::new(0) };
    static CANCEL: Cell<bool> = const { Cell::new(false) };
    /// A menu window was uncovered and needs drawing again.
    static DAMAGED: Cell<bool> = const { Cell::new(false) };
    /// When a click outside last closed a menu.
    static CLOSED_AT: Cell<u32> = const { Cell::new(0) };
}

/// The theme menus are drawn in, kept in step with the main window's.
pub fn set_theme(theme: Theme) {
    THEME.with(|t| t.set(Some(theme)));
}

fn theme() -> Theme {
    THEME.with(|t| t.get()).unwrap_or_else(|| Theme::pick(Default::default()))
}

/// Whether a menu is up.
pub fn is_open() -> bool {
    ROOT.with(|r| r.get()) != 0
}

/// Closes the open menu with nothing picked.
pub fn dismiss() {
    let root = ROOT.with(|r| r.get());
    if root == 0 {
        return;
    }
    CANCEL.with(|c| c.set(true));
    unsafe {
        if root == -1 {
            // Windows' own menu.
            let _ = EndMenu();
        } else {
            // Wake the menu's loop.
            let _ = PostMessageW(Some(HWND(root as *mut _)), WM_NULL, WPARAM(0), LPARAM(0));
        }
    }
}

/// Whether a click outside closed a menu a moment ago. The click is passed on to what was under
/// it, so the button that opened the menu uses this to close it rather than open it again.
pub fn just_dismissed() -> bool {
    let at = CLOSED_AT.with(|c| c.get());
    at != 0 && unsafe { GetTickCount() }.wrapping_sub(at) < 250
}

// Sizes in device-independent pixels.
const PAD: i32 = 5;
const ROW: i32 = 28;
const HEADING: i32 = 26;
const SEPARATOR: i32 = 9;
const GUTTER: i32 = 32;
const RIGHT: i32 = 14;
const NARROWEST: i32 = 200;
const WIDEST: i32 = 460;
const TIMER_SETTLE: usize = 1;

const CLASS: PCWSTR = w!("SlateMenu");

struct Fonts {
    label: HFONT,
    key: HFONT,
    heading: HFONT,
}

struct Level {
    hwnd: HWND,
    /// Which submenu this is: indexes from the top menu down.
    path: Vec<usize>,
    /// Top and height of each entry, in pixels from the window's top before any scrolling.
    rows: Vec<(i32, i32)>,
    /// How far a menu taller than the screen is scrolled, and how far it can be.
    scroll: i32,
    reach: i32,
    hover: Option<usize>,
    /// On screen.
    rect: RECT,
}

impl Drop for Level {
    fn drop(&mut self) {
        unsafe {
            let _ = DestroyWindow(self.hwnd);
        }
    }
}

fn entries_at<'a>(root: &'a [Entry], path: &[usize]) -> &'a [Entry] {
    let mut list = root;
    for &index in path {
        match &list[index] {
            Entry::Sub { entries, .. } => list = entries,
            _ => return &[],
        }
    }
    list
}

struct Popup<'a> {
    root: &'a [Entry],
    owner: HWND,
    theme: Theme,
    dpi: u32,
    fonts: Fonts,
    levels: Vec<Level>,
    /// The click outside that closed the menu, to pass on.
    outside: Option<(u32, WPARAM, POINT)>,
    /// Where the pointer last was. Windows reports a move whenever a window opens or closes
    /// under it, though it hasn't moved: those mustn't take the highlight from the keyboard.
    pointer: Option<POINT>,
    /// The highlight was put where it is with the keyboard, and stays while the pointer is
    /// somewhere off the menus.
    by_key: bool,
}

fn register() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| unsafe {
        let Ok(instance) = GetModuleHandleW(None) else { return };
        let class = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            style: CS_DROPSHADOW,
            lpfnWndProc: Some(level_proc),
            hInstance: instance.into(),
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            lpszClassName: CLASS,
            ..Default::default()
        };
        RegisterClassExW(&class);
    });
}

unsafe extern "system" fn level_proc(hwnd: HWND, message: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match message {
        WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
        WM_ERASEBKGND => LRESULT(1),
        WM_PAINT => {
            let mut paint = PAINTSTRUCT::default();
            unsafe {
                BeginPaint(hwnd, &mut paint);
                let _ = EndPaint(hwnd, &paint);
            }
            DAMAGED.with(|d| d.set(true));
            LRESULT(0)
        }
        // Something else took the mouse: another app came forward, or a dialog opened.
        WM_CAPTURECHANGED if ROOT.with(|r| r.get()) == hwnd.0 as isize => {
            CANCEL.with(|c| c.set(true));
            unsafe {
                let _ = PostMessageW(Some(hwnd), WM_NULL, WPARAM(0), LPARAM(0));
            }
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(hwnd, message, wparam, lparam) },
    }
}

impl Popup<'_> {
    fn px(&self, value: i32) -> i32 {
        scale(value, self.dpi)
    }

    /// Opens a level for the entries at `path`. `beside` is the parent's row, on screen, that a
    /// submenu hangs from.
    fn open(&mut self, path: Vec<usize>, at: POINT, corner: Corner, beside: Option<RECT>) -> Option<()> {
        let list = entries_at(self.root, &path);
        let mut rows = Vec::new();
        let mut top = self.px(PAD);
        let (mut label_width, mut key_width, mut arrows) = (0, 0, false);
        unsafe {
            let dc = GetDC(None);
            let previous = SelectObject(dc, self.fonts.label.into());
            for entry in list {
                let height = match entry {
                    Entry::Separator => self.px(SEPARATOR),
                    Entry::Heading(_) => self.px(HEADING),
                    _ => self.px(ROW),
                };
                rows.push((top, height));
                top += height;
                match entry {
                    Entry::Item { label, key, .. } => {
                        label_width = label_width.max(gfx::text_width(dc, label));
                        if !key.is_empty() {
                            SelectObject(dc, self.fonts.key.into());
                            key_width = key_width.max(gfx::text_width(dc, key));
                            SelectObject(dc, self.fonts.label.into());
                        }
                    }
                    Entry::Sub { label, .. } => {
                        arrows = true;
                        label_width = label_width.max(gfx::text_width(dc, label));
                    }
                    Entry::Heading(label) => {
                        SelectObject(dc, self.fonts.heading.into());
                        label_width = label_width.max(gfx::text_width(dc, label));
                        SelectObject(dc, self.fonts.label.into());
                    }
                    Entry::Separator => {}
                }
            }
            SelectObject(dc, previous);
            ReleaseDC(None, dc);
        }
        let after = if key_width > 0 { self.px(32) + key_width } else if arrows { self.px(22) } else { 0 };
        let width = (self.px(GUTTER) + label_width + after + self.px(RIGHT)).clamp(self.px(NARROWEST), self.px(WIDEST));
        let content = top + self.px(PAD);

        // On the screen the point is on, flipped or nudged to fit, and scrolled if it's taller.
        let mut monitor = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
        unsafe {
            let _ = GetMonitorInfoW(MonitorFromPoint(at, MONITOR_DEFAULTTONEAREST), &mut monitor);
        }
        let work = monitor.rcWork;
        let height = content.min(work.bottom - work.top - self.px(16)).max(self.px(ROW + 2 * PAD));
        let mut left = if corner == Corner::TopLeft { at.x } else { at.x - width };
        let mut top = if corner == Corner::BottomRight { at.y - height } else { at.y };
        if let Some(row) = beside {
            let overlap = self.px(4);
            left = row.right - overlap;
            if left + width > work.right {
                left = row.left - width + overlap;
            }
            top = row.top - self.px(PAD);
            if top + height > work.bottom {
                top = work.bottom - height;
            }
        } else {
            if left + width > work.right {
                left = at.x - width;
            }
            if top + height > work.bottom && corner != Corner::BottomRight {
                top = at.y - height;
            }
        }
        left = left.clamp(work.left, (work.right - width).max(work.left));
        top = top.clamp(work.top, (work.bottom - height).max(work.top));

        let hwnd = unsafe {
            let instance = GetModuleHandleW(None).ok()?;
            CreateWindowExW(WS_EX_TOOLWINDOW | WS_EX_TOPMOST | WS_EX_NOACTIVATE, CLASS, w!(""), WS_POPUP, left, top, width, height, Some(self.owner), None, Some(instance.into()), None).ok()?
        };
        unsafe {
            let round = DWMWCP_ROUND;
            let _ = DwmSetWindowAttribute(hwnd, DWMWA_WINDOW_CORNER_PREFERENCE, &round as *const _ as *const _, 4);
            let border = self.theme.edge.colorref();
            let _ = DwmSetWindowAttribute(hwnd, DWMWA_BORDER_COLOR, &border as *const _ as *const _, 4);
        }
        self.levels.push(Level { hwnd, path, rows, scroll: 0, reach: (content - height).max(0), hover: None, rect: RECT { left, top, right: left + width, bottom: top + height } });
        let index = self.levels.len() - 1;
        self.paint(index);
        unsafe {
            let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
            if index == 0 {
                ROOT.with(|r| r.set(hwnd.0 as isize));
                SetCapture(hwnd);
            }
        }
        Some(())
    }

    fn paint(&self, index: usize) {
        let theme = self.theme;
        let level = &self.levels[index];
        let list = entries_at(self.root, &level.path);
        let open_child = self.levels.get(index + 1).and_then(|next| next.path.last().copied());
        let (width, height) = (level.rect.right - level.rect.left, level.rect.bottom - level.rect.top);
        let px = |value: i32| scale(value, self.dpi);
        // The row under the pointer: the surface a step towards the text, whatever the theme.
        let lit = theme.card.mix(theme.text, if theme.dark { 0.09 } else { 0.07 });
        unsafe {
            let screen = GetDC(Some(level.hwnd));
            let dc = CreateCompatibleDC(Some(screen));
            let bitmap = gfx::pixel_bitmap(screen, width, height);
            let previous = SelectObject(dc, bitmap.into());
            let whole = RECT { left: 0, top: 0, right: width, bottom: height };
            gfx::fill(dc, &whole, theme.card);
            let saved = SaveDC(dc);
            if level.reach > 0 {
                let _ = IntersectClipRect(dc, 0, px(PAD), width, height - px(PAD));
            }
            for (at, (entry, &(top, tall))) in list.iter().zip(&level.rows).enumerate() {
                let top = top - level.scroll;
                if top + tall < 0 || top > height {
                    continue;
                }
                let row = RECT { left: px(PAD), top, right: width - px(PAD), bottom: top + tall };
                let label_area = RECT { left: px(GUTTER), right: width - px(RIGHT), ..row };
                match entry {
                    Entry::Separator => {
                        let middle = top + tall / 2;
                        gfx::fill(dc, &RECT { left: px(PAD + 8), top: middle, right: width - px(PAD + 8), bottom: middle + px(1).max(1) }, theme.divider);
                    }
                    Entry::Heading(label) => {
                        SelectObject(dc, self.fonts.heading.into());
                        gfx::text(dc, label, &RECT { top: top + px(3), ..label_area }, theme.tertiary, DT_LEFT | DT_END_ELLIPSIS);
                    }
                    Entry::Item { label, key, checked, enabled, .. } => {
                        if level.hover == Some(at) && *enabled {
                            gfx::round_rect(dc, &row, px(12), lit);
                        }
                        let ink = if *enabled { theme.text } else { theme.tertiary };
                        if *checked {
                            gfx::icon(dc, &RECT { right: px(GUTTER), ..row }, Icon::Check, px(14), ink);
                        }
                        let mut room = label_area;
                        if !key.is_empty() {
                            SelectObject(dc, self.fonts.key.into());
                            let key_width = gfx::text_width(dc, key);
                            gfx::text(dc, key, &label_area, theme.tertiary, DT_RIGHT);
                            room.right -= key_width + px(16);
                        }
                        SelectObject(dc, self.fonts.label.into());
                        gfx::text(dc, label, &room, ink, DT_LEFT | DT_END_ELLIPSIS);
                    }
                    Entry::Sub { label, .. } => {
                        if level.hover == Some(at) || open_child == Some(at) {
                            gfx::round_rect(dc, &row, px(12), lit);
                        }
                        SelectObject(dc, self.fonts.label.into());
                        gfx::text(dc, label, &RECT { right: width - px(RIGHT + 18), ..label_area }, theme.text, DT_LEFT | DT_END_ELLIPSIS);
                        gfx::icon(dc, &RECT { left: width - px(RIGHT + 14), right: width - px(RIGHT - 2), ..row }, Icon::Right, px(12), theme.tertiary);
                    }
                }
            }
            let _ = RestoreDC(dc, saved);
            // More above or below than fits: an arrow where it carries on.
            if level.scroll > 0 {
                let strip = RECT { bottom: px(PAD + 14), ..whole };
                gfx::fill(dc, &strip, theme.card);
                gfx::icon(dc, &strip, Icon::Up, px(12), theme.secondary);
            }
            if level.scroll < level.reach {
                let strip = RECT { top: height - px(PAD + 14), ..whole };
                gfx::fill(dc, &strip, theme.card);
                gfx::icon(dc, &strip, Icon::Down, px(12), theme.secondary);
            }
            let _ = BitBlt(screen, 0, 0, width, height, Some(dc), 0, 0, SRCCOPY);
            SelectObject(dc, previous);
            gfx::free_bitmap(bitmap);
            let _ = DeleteDC(dc);
            ReleaseDC(Some(level.hwnd), screen);
        }
    }

    fn repaint_all(&self) {
        for index in 0..self.levels.len() {
            self.paint(index);
        }
    }

    /// The level and row under a screen point, deepest level first.
    fn at(&self, point: POINT) -> Option<(usize, Option<usize>)> {
        for (index, level) in self.levels.iter().enumerate().rev() {
            let rect = level.rect;
            if point.x >= rect.left && point.x < rect.right && point.y >= rect.top && point.y < rect.bottom {
                let y = point.y - rect.top + level.scroll;
                return Some((index, level.rows.iter().position(|&(top, tall)| y >= top && y < top + tall)));
            }
        }
        None
    }

    fn set_hover(&mut self, index: usize, row: Option<usize>) {
        if self.levels[index].hover != row {
            self.levels[index].hover = row;
            self.paint(index);
        }
    }

    fn scroll_by(&mut self, index: usize, amount: i32) {
        let level = &mut self.levels[index];
        let scroll = (level.scroll + amount).clamp(0, level.reach);
        if scroll != level.scroll {
            level.scroll = scroll;
            // A submenu would be left hanging from a row that moved.
            self.levels.truncate(index + 1);
            self.paint(index);
        }
    }

    /// Scrolls a tall menu so its highlighted row shows.
    fn reveal(&mut self, index: usize) {
        let level = &self.levels[index];
        let Some((top, tall)) = level.hover.map(|row| level.rows[row]) else { return };
        let height = level.rect.bottom - level.rect.top;
        let edge = self.px(PAD + 14);
        let (above, below) = (top - level.scroll - edge, top + tall - level.scroll - (height - edge));
        if above < 0 {
            self.scroll_by(index, above);
        } else if below > 0 {
            self.scroll_by(index, below);
        }
    }

    fn close_below(&mut self, index: usize) {
        if self.levels.len() > index + 1 {
            self.levels.truncate(index + 1);
            self.paint(index);
        }
    }

    /// Opens the submenu at a row of a level, closing anything deeper first.
    fn open_sub(&mut self, index: usize, row: usize) {
        if self.levels.len() > index + 1 && self.levels[index + 1].path.last() == Some(&row) {
            return;
        }
        self.levels.truncate(index + 1);
        let level = &self.levels[index];
        let (top, tall) = level.rows[row];
        let top = level.rect.top + top - level.scroll;
        let beside = RECT { left: level.rect.left, top, right: level.rect.right, bottom: top + tall };
        let mut path = level.path.clone();
        path.push(row);
        let _ = self.open(path, POINT { x: beside.right, y: beside.top }, Corner::TopLeft, Some(beside));
        self.paint(index);
    }

    /// Moves the highlight in the deepest level to the next row that can be picked.
    fn step(&mut self, down: bool, from_end: bool) {
        let index = self.levels.len() - 1;
        let list = entries_at(self.root, &self.levels[index].path);
        let count = list.len();
        if count == 0 {
            return;
        }
        let mut at = match self.levels[index].hover {
            Some(at) if !from_end => at,
            _ if down => count - 1,
            _ => 0,
        };
        for _ in 0..count {
            at = if down { (at + 1) % count } else { (at + count - 1) % count };
            if list[at].selectable() {
                self.set_hover(index, Some(at));
                self.reveal(index);
                return;
            }
        }
    }

    /// A letter or number: the next row that starts with it.
    fn jump(&mut self, typed: char) {
        let index = self.levels.len() - 1;
        let list = entries_at(self.root, &self.levels[index].path);
        let count = list.len();
        let start = self.levels[index].hover.map_or(0, |at| at + 1);
        let found = (0..count).map(|offset| (start + offset) % count).find(|&at| list[at].selectable() && list[at].label().chars().next().is_some_and(|first| first.to_lowercase().eq(typed.to_lowercase())));
        if let Some(at) = found {
            self.set_hover(index, Some(at));
            self.reveal(index);
        }
    }

    /// Enter or a click on a row: an item's id, or a submenu to step into.
    fn activate(&mut self, index: usize, row: usize, by_key: bool) -> Option<usize> {
        match &entries_at(self.root, &self.levels[index].path)[row] {
            Entry::Item { id, enabled: true, .. } => Some(*id),
            Entry::Sub { .. } => {
                self.open_sub(index, row);
                if by_key && self.levels.len() > index + 1 {
                    self.step(true, true);
                }
                None
            }
            _ => None,
        }
    }

    fn is_sub(&self, index: usize, row: usize) -> bool {
        matches!(entries_at(self.root, &self.levels[index].path)[row], Entry::Sub { .. })
    }

    fn run(&mut self) -> usize {
        let mut message = MSG::default();
        loop {
            let Some(root) = self.levels.first().map(|level| level.hwnd) else { return 0 };
            if CANCEL.with(|c| c.get()) || unsafe { GetCapture() } != root {
                return 0;
            }
            if !unsafe { GetMessageW(&mut message, None, 0, 0) }.as_bool() {
                unsafe { PostQuitMessage(message.wParam.0 as i32) };
                return 0;
            }
            let pointer = || {
                let mut point = POINT { x: (message.lParam.0 & 0xFFFF) as i16 as i32, y: ((message.lParam.0 >> 16) & 0xFFFF) as i16 as i32 };
                unsafe {
                    let _ = ClientToScreen(message.hwnd, &mut point);
                }
                point
            };
            if message.message == WM_MOUSEMOVE {
                let point = pointer();
                if self.pointer.replace(point) == Some(point) {
                    continue;
                }
            }
            match message.message {
                WM_MOUSEMOVE => match self.at(pointer()) {
                    Some((index, row)) => {
                        self.by_key = false;
                        let row = row.filter(|&row| entries_at(self.root, &self.levels[index].path)[row].selectable());
                        self.set_hover(index, row);
                        let Some(row) = row else { continue };
                        if self.levels.len() > index + 1 && self.levels[index + 1].path.last() != Some(&row) {
                            // Another submenu is open from this level. The pointer may only be
                            // crossing on its way into it, so wait for it to settle.
                            unsafe {
                                SetTimer(Some(root), TIMER_SETTLE, 220, None);
                            }
                        } else if self.is_sub(index, row) {
                            self.open_sub(index, row);
                        }
                    }
                    None if self.by_key => {}
                    None => {
                        // Off the menus: an open submenu's row stays lit, nothing else.
                        let deepest = self.levels.len() - 1;
                        self.set_hover(deepest, None);
                    }
                },
                WM_TIMER if message.hwnd == root && message.wParam.0 == TIMER_SETTLE => {
                    let mut point = POINT::default();
                    unsafe {
                        let _ = KillTimer(Some(root), TIMER_SETTLE);
                        let _ = GetCursorPos(&mut point);
                    }
                    if let Some((index, Some(row))) = self.at(point) {
                        if self.levels[index].hover == Some(row) && self.levels.len() > index + 1 {
                            if self.is_sub(index, row) { self.open_sub(index, row) } else { self.close_below(index) }
                        }
                    }
                }
                WM_LBUTTONDOWN | WM_RBUTTONDOWN | WM_MBUTTONDOWN | WM_XBUTTONDOWN => {
                    let point = pointer();
                    if self.at(point).is_none() {
                        // A click elsewhere closes the menu, and still counts where it landed.
                        CLOSED_AT.with(|c| c.set(unsafe { GetTickCount() }.max(1)));
                        self.outside = Some((message.message, message.wParam, point));
                        return 0;
                    }
                }
                WM_LBUTTONUP | WM_RBUTTONUP => {
                    if let Some((index, Some(row))) = self.at(pointer()) {
                        if let Some(id) = self.activate(index, row, false) {
                            return id;
                        }
                    }
                }
                WM_MOUSEWHEEL => {
                    let point = POINT { x: (message.lParam.0 & 0xFFFF) as i16 as i32, y: ((message.lParam.0 >> 16) & 0xFFFF) as i16 as i32 };
                    let index = self.at(point).map_or(self.levels.len() - 1, |(index, _)| index);
                    let turned = (message.wParam.0 >> 16) as i16 as i32;
                    self.scroll_by(index, -turned * self.px(ROW) * 2 / 120);
                }
                WM_KEYDOWN | WM_SYSKEYDOWN => {
                    self.by_key = true;
                    let deepest = self.levels.len() - 1;
                    let vk = message.wParam.0 as u16;
                    match VIRTUAL_KEY(vk) {
                        VK_DOWN => self.step(true, false),
                        VK_UP => self.step(false, false),
                        VK_HOME => self.step(true, true),
                        VK_END => self.step(false, true),
                        VK_RIGHT => {
                            if let Some(row) = self.levels[deepest].hover.filter(|&row| self.is_sub(deepest, row)) {
                                self.activate(deepest, row, true);
                            }
                        }
                        VK_LEFT if deepest > 0 => self.close_below(deepest - 1),
                        VK_ESCAPE => {
                            if deepest == 0 {
                                return 0;
                            }
                            self.close_below(deepest - 1);
                        }
                        VK_RETURN | VK_SPACE => {
                            if let Some(row) = self.levels[deepest].hover {
                                if let Some(id) = self.activate(deepest, row, true) {
                                    return id;
                                }
                            }
                        }
                        VK_MENU | VK_F10 | VK_APPS | VK_TAB => return 0,
                        _ if (0x30..=0x39).contains(&vk) || (0x41..=0x5A).contains(&vk) => self.jump(vk as u8 as char),
                        _ => {}
                    }
                }
                WM_KEYUP | WM_SYSKEYUP | WM_CHAR | WM_SYSCHAR | WM_LBUTTONDBLCLK | WM_RBUTTONDBLCLK | WM_MBUTTONUP | WM_XBUTTONUP => {}
                _ => unsafe {
                    DispatchMessageW(&message);
                },
            }
            if DAMAGED.with(|d| d.replace(false)) {
                self.repaint_all();
            }
        }
    }
}

/// Gives a click that closed the menu to the window it landed on, if that's part of Slate, as
/// Windows does for its own menus.
fn pass_on(owner: HWND, message: u32, wparam: WPARAM, at: POINT) {
    unsafe {
        let target = WindowFromPoint(at);
        if target.is_invalid() || GetAncestor(target, GA_ROOT) != GetAncestor(owner, GA_ROOT) {
            return;
        }
        let place = LPARAM(((at.y as u16 as isize) << 16) | at.x as u16 as isize);
        // Only what's inside the window: its title bar and edges take a real click.
        if SendMessageW(target, WM_NCHITTEST, None, Some(place)).0 as u32 != HTCLIENT {
            return;
        }
        let mut point = at;
        let _ = ScreenToClient(target, &mut point);
        let _ = PostMessageW(Some(target), message, wparam, LPARAM(((point.y as u16 as isize) << 16) | point.x as u16 as isize));
    }
}

/// Windows' own menu, for High Contrast.
fn native(entries: &[Entry], owner: HWND, at: POINT, corner: Corner) -> usize {
    unsafe fn build(entries: &[Entry]) -> HMENU {
        unsafe {
            let menu = CreatePopupMenu().unwrap_or_default();
            for entry in entries {
                match entry {
                    Entry::Item { id, label, key, checked, enabled } => {
                        let text = if key.is_empty() { label.replace('&', "&&") } else { format!("{}\t{key}", label.replace('&', "&&")) };
                        let flags = if !enabled { MF_GRAYED } else if *checked { MF_CHECKED } else { MF_STRING };
                        let _ = AppendMenuW(menu, flags, *id, PCWSTR(wide(&text).as_ptr()));
                    }
                    Entry::Heading(label) => {
                        let _ = AppendMenuW(menu, MF_GRAYED, 0, PCWSTR(wide(&label.replace('&', "&&")).as_ptr()));
                    }
                    Entry::Sub { label, entries } => {
                        let _ = AppendMenuW(menu, MF_POPUP, build(entries).0 as usize, PCWSTR(wide(&label.replace('&', "&&")).as_ptr()));
                    }
                    Entry::Separator => {
                        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, None);
                    }
                }
            }
            menu
        }
    }
    unsafe {
        let menu = build(entries);
        let flags = TPM_RETURNCMD | TPM_NONOTIFY | if corner == Corner::TopLeft { TPM_LEFTALIGN } else { TPM_RIGHTALIGN } | if corner == Corner::BottomRight { TPM_BOTTOMALIGN } else { TPM_TOPALIGN };
        ROOT.with(|r| r.set(-1));
        let picked = TrackPopupMenu(menu, flags, at.x, at.y, Some(0), owner, None).0 as usize;
        ROOT.with(|r| r.set(0));
        let _ = DestroyMenu(menu);
        picked
    }
}
