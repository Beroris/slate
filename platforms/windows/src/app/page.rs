//! The settings page, in place of the window's contents while it's open, the way Windows 11's own
//! apps do it. A rail on the left holds its four pages, as in the suite's other apps; each page is
//! plain rows split by hairlines, each with a title, a line saying what it does, and a switch, a
//! choice or a button on the right. Changes apply at once and are saved straight away.
//!
//! Everything is painted with GDI like the rest of the window, and works from the keyboard: the
//! arrow keys and Tab move between settings, Space or Enter changes one, Ctrl+Tab changes page,
//! Esc goes back.

use super::{App, cmd, command, layout, update_title};
use crate::gfx::{self, Rgb};
use crate::util::{self, scale};
use crate::{startup, update};
use slate_core::settings::{NoteSort, Settings, ThemeChoice};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::PCWSTR;

// Sizes, in device-independent pixels.
const RAIL: i32 = 212;
const COLUMN: i32 = 680;
const ROW: i32 = 62;
const ROW_SHORT: i32 = 46;
const CARD: i32 = 68;
/// Where the page's own content starts, below its title.
const TOP: i32 = 104;

pub const SOURCE: &str = "https://github.com/Beroris/slate";

/// The pages: name, the line under its title, and its icon.
const PAGES: [(&str, &str, Icon); 4] = [
    ("General", "How Slate looks, and keeping it up to date.", Icon::General),
    ("Editor", "How notes and files behave as you write.", Icon::Editor),
    ("Windows", "How Slate fits in with Windows.", Icon::Windows),
    ("About", "Where your notes are kept, and where Slate comes from.", Icon::About),
];

#[derive(Clone, Copy)]
enum Icon {
    General,
    Editor,
    Windows,
    About,
}

#[derive(Default)]
pub struct Page {
    /// Which of `PAGES` is showing.
    section: usize,
    scroll: i32,
    /// How tall the page's content is, from the last paint.
    content: i32,
    /// The setting the keyboard is on. Its ring shows only once the keyboard has been used.
    focus: Option<&'static str>,
    keyboard: bool,
    hover: Option<Hit>,
    /// Where each setting was last painted, before clipping.
    placed: Vec<Placed>,
    /// The scroll they were painted at.
    painted: i32,
    back: RECT,
    rail: Vec<RECT>,
}

#[derive(Clone)]
struct Placed {
    key: &'static str,
    row: RECT,
    control: RECT,
    /// A segmented control's parts.
    parts: Vec<RECT>,
}

impl Page {
    /// Where each setting is now: as last painted, moved by any scrolling since.
    fn at(&self) -> Vec<Placed> {
        let shift = self.painted - self.scroll;
        let moved = |r: &RECT| RECT { top: r.top + shift, bottom: r.bottom + shift, ..*r };
        self.placed.iter().map(|p| Placed { key: p.key, row: moved(&p.row), control: moved(&p.control), parts: p.parts.iter().map(moved).collect() }).collect()
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Hit {
    Back,
    Section(usize),
    Row(&'static str),
    /// One part of a segmented control.
    Part(&'static str, usize),
}

enum Control {
    /// On or off, and the command that flips it.
    Switch(bool, usize),
    /// The current choice, and each choice's command, label and whether it's the current one.
    Choice(String, Vec<(usize, String, bool)>),
    /// A few short choices side by side, each a command, a label and whether it's current.
    Segmented(Vec<(usize, String, bool)>),
    /// A label, its command (none while it can't be used) and whether it's the main action.
    Button(String, Option<usize>, bool),
}

struct Setting {
    key: &'static str,
    title: String,
    detail: String,
    control: Control,
}

enum Line {
    Section(&'static str),
    Setting(Setting),
    /// Slate's version and updates, as a card with the app's icon.
    Card(Setting),
}

fn switch(key: &'static str, title: &str, detail: &str, on: bool, id: usize) -> Line {
    Line::Setting(Setting { key, title: title.into(), detail: detail.into(), control: Control::Switch(on, id) })
}

fn options<T: PartialEq + Copy>(current: T, options: &[(usize, String, T)]) -> Vec<(usize, String, bool)> {
    options.iter().map(|(id, label, v)| (*id, label.clone(), *v == current)).collect()
}

fn choice<T: PartialEq + Copy>(key: &'static str, title: &str, detail: &str, current: T, list: &[(usize, String, T)]) -> Line {
    let value = list.iter().find(|(_, _, v)| *v == current).map(|(_, label, _)| label.clone()).unwrap_or_default();
    Line::Setting(Setting { key, title: title.into(), detail: detail.into(), control: Control::Choice(value, options(current, list)) })
}

fn button(key: &'static str, title: &str, detail: &str, label: &str, id: Option<usize>, primary: bool) -> Line {
    Line::Setting(Setting { key, title: title.into(), detail: detail.into(), control: Control::Button(label.into(), id, primary) })
}

fn sizes(list: &[u8], first: usize) -> Vec<(usize, String, u8)> {
    list.iter().enumerate().map(|(index, size)| (first + index, format!("{size} px"), *size)).collect()
}

/// Everything on one page, top to bottom, as things stand.
fn lines(state: &App, section: usize) -> Vec<Line> {
    let s = &state.settings;
    match section {
        0 => {
            let (detail, label, id, primary) = match update::phase() {
                update::Phase::Idle => ("See whether there's a newer version.".to_string(), "Check now", Some(cmd::UPDATE), false),
                update::Phase::UpToDate => ("This is the newest version.".to_string(), "Check now", Some(cmd::UPDATE), false),
                update::Phase::Checking => ("Looking for updates\u{2026}".to_string(), "Check now", None, false),
                update::Phase::Downloading(version) => (format!("Downloading Slate {version}\u{2026}"), "Check now", None, false),
                update::Phase::Ready(version) => (format!("Slate {version} is downloaded and checked."), "Install and restart", Some(cmd::UPDATE), true),
                update::Phase::Available(version) => (format!("Slate {version} is out. This copy can't install it itself."), "Get it", Some(cmd::UPDATE), true),
                update::Phase::Installing => ("Installing\u{2026}".to_string(), "Check now", None, false),
                update::Phase::Failed(error) => (format!("Couldn't check: {}", error.lines().next().unwrap_or_default()), "Try again", Some(cmd::UPDATE), false),
            };
            let themes = [(cmd::THEME_SYSTEM, "Match Windows".to_string(), ThemeChoice::System), (cmd::THEME_LIGHT, "Light".into(), ThemeChoice::Light), (cmd::THEME_DARK, "Dark".into(), ThemeChoice::Dark)];
            vec![
                Line::Card(Setting { key: "version", title: format!("Slate {}", update::CURRENT), detail, control: Control::Button(label.into(), id, primary) }),
                Line::Section("Appearance"),
                Line::Setting(Setting { key: "theme", title: "Theme".into(), detail: "Light or dark, or the same as Windows.".into(), control: Control::Segmented(options(s.theme, &themes)) }),
                choice("note-size", "Note text size", "Notes and Markdown files.", s.note_text_size, &sizes(&Settings::NOTE_SIZES, cmd::NOTE_SIZE)),
                choice("code-size", "Code text size", "Code and plain-text files.", s.code_text_size, &sizes(&Settings::CODE_SIZES, cmd::CODE_SIZE)),
                switch("smooth", "Smooth scrolling", "The mouse wheel glides instead of jumping, when Windows' animation effects are on.", s.smooth_scrolling, cmd::SMOOTH),
                Line::Section("Updates"),
                switch("auto-update", "Check for updates automatically", "Looks on GitHub shortly after Slate starts and once a day.", s.check_updates, cmd::AUTO_UPDATE),
            ]
        }
        1 => vec![
            Line::Section("Notes"),
            switch("format", "Format as I type", "Typing **bold**, # or - [ ] turns into formatting. Off shows the Markdown.", s.format_as_you_type, cmd::FORMAT),
            switch("wrap-notes", "Wrap long lines", "In notes and Markdown files. Alt+Z switches it.", s.word_wrap_notes, cmd::WRAP_NOTES),
            choice(
                "sort",
                "Sort notes by",
                "Pinned notes stay at the top.",
                s.sort,
                &[(cmd::SORT_MODIFIED, "Last changed".into(), NoteSort::Modified), (cmd::SORT_CREATED, "Created".into(), NoteSort::Created), (cmd::SORT_TITLE, "Title".into(), NoteSort::Title)],
            ),
            Line::Section("Files"),
            switch("sidebar-files", "Show notes beside files", "Off opens files as a plain editor. Ctrl+\\ shows or hides the notes either way.", s.sidebar_with_files, cmd::SIDEBAR_FILES),
            switch("wrap-files", "Wrap long lines", "In code and plain-text files. Alt+Z switches it.", s.word_wrap_files, cmd::WRAP_FILES),
            switch("line-numbers", "Line numbers", "Beside code and plain-text files.", s.line_numbers, cmd::LINE_NUMBERS),
            Line::Section("Editing"),
            choice(
                "tab-size",
                "Tab size",
                "How wide a tab is, and how many spaces Tab puts in.",
                s.tab_size,
                &Settings::TAB_SIZES.iter().enumerate().map(|(index, size)| (cmd::TAB_SIZE + index, format!("{size} spaces"), *size)).collect::<Vec<_>>(),
            ),
            switch("spaces", "Indent with spaces", "Tab puts in spaces, in files that don't already use tabs.", s.insert_spaces, cmd::SPACES),
            switch("vim", "Vim keys", "Vim's modes and keys, in notes and files.", s.vim, cmd::VIM),
        ],
        2 => {
            let mut lines = vec![
                Line::Section("Starting"),
                switch("sign-in", "Start Slate when I sign in", "It opens minimized to the taskbar.", startup::enabled(), cmd::SIGN_IN),
                Line::Section("Files"),
                button("default-app", "Open files with Slate", "Choose which kinds of file open in Slate, in Windows' Default apps.", "Default apps", Some(cmd::DEFAULT_APP), false),
                switch("dark-file-icons", "Dark file icons", "Text files that open in Slate show a dark page in File Explorer instead of a light one.", s.dark_file_icons, cmd::DARK_FILE_ICONS),
            ];
            if util::orbit_database().is_some() {
                lines.push(Line::Section("Orbit"));
                lines.push(button("orbit", "Import notes from Orbit", "Copies Orbit's notes into a folder named Orbit. Orbit's own notes stay as they are.", "Import", Some(cmd::IMPORT_ORBIT), false));
            }
            lines
        }
        _ => vec![
            Line::Section("Your notes"),
            button("data", "Notes and settings", &state.dir.display().to_string(), "Open folder", Some(cmd::DATA_FOLDER), false),
            Line::Section("Slate"),
            button("source", "Source and license", "Slate is free software under the GPL-3.0. Geist is used under the SIL Open Font License.", "GitHub", Some(cmd::SOURCE), false),
        ],
    }
}

fn settings(lines: &[Line]) -> impl Iterator<Item = &Setting> {
    lines.iter().filter_map(|line| match line {
        Line::Setting(setting) | Line::Card(setting) => Some(setting),
        Line::Section(_) => None,
    })
}

/// Whether the setting does something when chosen.
fn live(setting: &Setting) -> bool {
    !matches!(setting.control, Control::Button(_, None, _))
}

fn section(state: &App) -> usize {
    state.page.as_ref().map_or(0, |page| page.section)
}

// --- Opening and closing --------------------------------------------------------------------

pub fn open(state: &mut App) {
    if state.page.is_none() {
        state.page = Some(Page::default());
    }
    layout(state);
    unsafe {
        let _ = windows::Win32::UI::Input::KeyboardAndMouse::SetFocus(Some(state.hwnd));
    }
    super::set_window_text(state.hwnd, "Settings \u{2014} Slate");
}

/// Back to the documents, as they were.
pub fn close(state: &mut App) {
    if state.page.take().is_none() {
        return;
    }
    layout(state);
    match state.current() {
        Some(tab) => {
            unsafe {
                let _ = ShowWindow(tab, SW_SHOW);
            }
            crate::doc::focus(tab);
        }
        None => unsafe {
            let _ = SetFocus(Some(state.search));
        },
    }
    update_title(state);
}

fn show_section(state: &mut App, index: usize) {
    if let Some(page) = state.page.as_mut() {
        if page.section != index {
            page.section = index;
            page.scroll = 0;
            page.focus = None;
            page.placed.clear();
        }
    }
    super::invalidate(state.hwnd);
}

// --- Painting -------------------------------------------------------------------------------

struct Colours {
    rail: Rgb,
    page: Rgb,
    /// The version card.
    card: Rgb,
    /// A button's or a chosen segment's fill, and a quiet control's hover.
    control: Rgb,
    /// A button's or segmented control's outline.
    edge: Rgb,
    /// A segmented control's well.
    well: Rgb,
}

fn colours(state: &App) -> Colours {
    let theme = state.theme;
    if theme.dark {
        Colours { rail: theme.sidebar, page: theme.background, card: Rgb(28, 28, 32), control: Rgb(44, 44, 51), edge: Rgb(54, 54, 62), well: Rgb(28, 28, 32) }
    } else {
        Colours { rail: theme.sidebar, page: theme.background, card: Rgb(250, 250, 252), control: theme.background, edge: Rgb(222, 222, 228), well: Rgb(240, 240, 244) }
    }
}

fn pen(width: i32, color: Rgb) -> HPEN {
    let brush = LOGBRUSH { lbStyle: BS_SOLID, lbColor: color.colorref(), lbHatch: 0 };
    unsafe { ExtCreatePen(PS_GEOMETRIC | PS_SOLID | PS_ENDCAP_ROUND | PS_JOIN_ROUND, width.max(1) as u32, &brush, None) }
}

fn lines_with(dc: HDC, width: i32, color: Rgb, strokes: &[&[POINT]]) {
    unsafe {
        let pen = pen(width, color);
        let previous = SelectObject(dc, pen.into());
        for stroke in strokes {
            let _ = Polyline(dc, stroke);
        }
        SelectObject(dc, previous);
        let _ = DeleteObject(pen.into());
    }
}

/// An outlined shape with a round pen and no fill: a rounded box, or a circle when `radius` is
/// half its size.
fn outline(dc: HDC, rect: &RECT, radius: i32, width: i32, color: Rgb) {
    unsafe {
        let pen = pen(width, color);
        let previous_pen = SelectObject(dc, pen.into());
        let previous_brush = SelectObject(dc, GetStockObject(NULL_BRUSH));
        let _ = RoundRect(dc, rect.left, rect.top, rect.right, rect.bottom, radius, radius);
        SelectObject(dc, previous_pen);
        SelectObject(dc, previous_brush);
        let _ = DeleteObject(pen.into());
    }
}

/// A smooth circle with its top left at (x, y), on a plain `back`.
fn circle(dc: HDC, x: i32, y: i32, diameter: i32, color: Rgb, back: Rgb) {
    let radius = diameter as f32 / 2.0;
    gfx::dot(dc, x as f32 + radius, y as f32 + radius, diameter as f32, color, back);
}

fn inside(rect: &RECT, x: i32, y: i32) -> bool {
    x >= rect.left && x < rect.right && y >= rect.top && y < rect.bottom
}

/// The rail's page icons: thin line drawings centred on (x, y), 16px across.
fn paint_icon(dc: HDC, icon: Icon, x: i32, y: i32, px: &dyn Fn(i32) -> i32, color: Rgb, back: Rgb) {
    let w = (px(3) / 2).max(1);
    let p = |dx: i32, dy: i32| POINT { x: x + px(dx), y: y + px(dy) };
    match icon {
        Icon::General => {
            // Two sliders.
            lines_with(dc, w, color, &[&[p(-7, -3), p(7, -3)], &[p(-7, 4), p(7, 4)]]);
            for (cx, cy) in [(-2, -3), (3, 4)] {
                circle(dc, x + px(cx) - px(3), y + px(cy) - px(3), px(6), color, back);
                circle(dc, x + px(cx) - px(3) + w, y + px(cy) - px(3) + w, px(6) - w * 2, back, color);
            }
        }
        Icon::Editor => lines_with(dc, w, color, &[&[p(-7, -5), p(7, -5)], &[p(-7, 0), p(4, 0)], &[p(-7, 5), p(0, 5)]]),
        Icon::Windows => {
            outline(dc, &RECT { left: x - px(8), top: y - px(7), right: x + px(8), bottom: y + px(7) }, px(4), w, color);
            lines_with(dc, w, color, &[&[p(-7, -3), p(7, -3)]]);
        }
        Icon::About => {
            outline(dc, &RECT { left: x - px(8), top: y - px(8), right: x + px(8), bottom: y + px(8) }, px(16), w, color);
            lines_with(dc, w, color, &[&[p(0, -1), p(0, 4)]]);
            circle(dc, x - px(1), y - px(5), px(2).max(2), color, back);
        }
    }
}

/// The content column: from beside the rail, up to `COLUMN` wide.
fn column(state: &App, client: &RECT) -> (i32, i32) {
    let left = client.left + state.px(RAIL) + state.px(40);
    let right = (client.right - state.px(40)).min(left + state.px(COLUMN)).max(left + state.px(200));
    (left, right)
}

pub fn paint(state: &mut App, dc: HDC, client: RECT) {
    let theme = state.theme;
    let dpi = state.dpi;
    let px = |v: i32| scale(v, dpi);
    let colours = colours(state);
    let current = section(state);
    let lines = lines(state, current);
    let Some(page) = state.page.as_ref() else { return };
    let (scroll, hover, focus) = (page.scroll, page.hover, if page.keyboard { page.focus } else { None });
    let rail_right = client.left + px(RAIL);
    let (left, right) = column(state, &client);
    let mut placed = Vec::new();
    unsafe {
        let previous = SelectObject(dc, state.fonts.ui.into());

        // The page, scrolled under nothing: the rail sits beside it.
        let area = RECT { left: rail_right, ..client };
        gfx::fill(dc, &area, colours.page);
        let saved = SaveDC(dc);
        let _ = IntersectClipRect(dc, area.left, area.top, area.right, area.bottom);
        let (name, about, _) = PAGES[current];
        let mut y = px(28) - scroll;
        SelectObject(dc, state.fonts.heading.into());
        gfx::text(dc, name, &RECT { left, top: y, right, bottom: y + px(32) }, theme.text, DT_LEFT);
        SelectObject(dc, state.fonts.ui.into());
        gfx::text(dc, about, &RECT { left, top: y + px(34), right, bottom: y + px(54) }, theme.secondary, DT_LEFT | DT_END_ELLIPSIS);
        y = px(TOP) - scroll;
        let mut first_in_section = true;
        for (index, line) in lines.iter().enumerate() {
            match line {
                Line::Section(label) => {
                    if index > 0 {
                        y += px(26);
                    }
                    SelectObject(dc, state.fonts.strong.into());
                    gfx::text(dc, label, &RECT { left, top: y, right, bottom: y + px(24) }, theme.text, DT_LEFT);
                    y += px(28);
                    first_in_section = true;
                }
                Line::Card(setting) => {
                    let card = RECT { left, top: y, right, bottom: y + px(CARD) };
                    let hovered = hover.is_some_and(|h| matches!(h, Hit::Row(k) if k == setting.key));
                    let control = paint_card(state, dc, &card, setting, &colours, hovered, focus == Some(setting.key));
                    placed.push(Placed { key: setting.key, row: card, control, parts: Vec::new() });
                    y += px(CARD) + px(8);
                    first_in_section = true;
                }
                Line::Setting(setting) => {
                    let height = px(if setting.detail.is_empty() { ROW_SHORT } else { ROW });
                    let row = RECT { left, top: y, right, bottom: y + height };
                    if !first_in_section {
                        gfx::fill(dc, &RECT { bottom: y + px(1).max(1), ..row }, theme.divider);
                    }
                    let (control, parts) = paint_setting(state, dc, &row, setting, &colours, hover, focus == Some(setting.key));
                    placed.push(Placed { key: setting.key, row, control, parts });
                    y += height;
                    first_in_section = false;
                }
            }
        }
        let content = y + scroll + px(40);
        let _ = RestoreDC(dc, saved);

        // The rail.
        let rail = RECT { right: rail_right, ..client };
        gfx::fill(dc, &rail, colours.rail);
        gfx::fill(dc, &RECT { left: rail_right - px(1).max(1), ..rail }, theme.divider);
        let back = RECT { left: rail.left + px(8), top: px(12), right: rail_right - px(8), bottom: px(12 + 36) };
        if hover == Some(Hit::Back) {
            gfx::round_rect(dc, &back, px(8), theme.selection);
        }
        let (cx, cy, half) = (back.left + px(20), (back.top + back.bottom) / 2, px(6));
        lines_with(
            dc,
            (px(3) / 2).max(1),
            theme.text,
            &[&[POINT { x: cx, y: cy - half }, POINT { x: cx - half, y: cy }, POINT { x: cx, y: cy + half }], &[POINT { x: cx - half, y: cy }, POINT { x: cx + half + px(1), y: cy }]],
        );
        SelectObject(dc, state.fonts.title.into());
        gfx::text(dc, "Settings", &RECT { left: back.left + px(40), right: back.right, ..back }, theme.text, DT_LEFT);
        let mut rail_hits = Vec::new();
        let mut y = px(64);
        for (index, (name, _, icon)) in PAGES.iter().enumerate() {
            let item = RECT { left: rail.left + px(8), top: y, right: rail_right - px(8), bottom: y + px(34) };
            let chosen = index == current;
            let fill = if chosen { theme.selection } else if hover == Some(Hit::Section(index)) { colours.rail.mix(theme.selection, 0.6) } else { colours.rail };
            if fill != colours.rail {
                gfx::round_rect(dc, &item, px(8), fill);
            }
            let ink = if chosen { theme.text } else { theme.secondary };
            paint_icon(dc, *icon, item.left + px(20), (item.top + item.bottom) / 2, &px, ink, fill);
            SelectObject(dc, if chosen { state.fonts.medium.into() } else { state.fonts.ui.into() });
            gfx::text(dc, name, &RECT { left: item.left + px(40), right: item.right - px(8), ..item }, ink, DT_LEFT);
            rail_hits.push(item);
            y += px(36);
        }
        SelectObject(dc, state.fonts.small.into());
        let foot = RECT { left: rail.left + px(20), top: client.bottom - px(40), right: rail_right - px(12), bottom: client.bottom - px(14) };
        gfx::text(dc, &format!("Slate {}", update::CURRENT), &foot, theme.tertiary, DT_LEFT);
        SelectObject(dc, previous);

        if let Some(page) = state.page.as_mut() {
            page.placed = placed;
            page.painted = scroll;
            page.content = content;
            page.back = back;
            page.rail = rail_hits;
        }
    }
}

/// The keyboard's ring around a row or card.
fn ring(state: &App, dc: HDC, rect: &RECT, radius: i32) {
    let px = |v: i32| scale(v, state.dpi);
    let around = RECT { left: rect.left - px(8), top: rect.top + px(2), right: rect.right + px(8), bottom: rect.bottom - px(2) };
    outline(dc, &around, radius, px(2), state.theme.accent);
}

/// The version card at the top of General: the app's icon, its version and the update button.
fn paint_card(state: &App, dc: HDC, card: &RECT, setting: &Setting, colours: &Colours, hovered: bool, focused: bool) -> RECT {
    let theme = state.theme;
    let px = |v: i32| scale(v, state.dpi);
    gfx::round_rect(dc, card, px(10), colours.card);
    super::frame(dc, card, px(10), theme.divider);
    if focused {
        outline(dc, card, px(10), px(2), theme.accent);
    }
    let middle = (card.top + card.bottom) / 2;
    let size = px(32);
    unsafe {
        if let Ok(instance) = GetModuleHandleW(None) {
            if let Ok(icon) = LoadImageW(Some(instance.into()), PCWSTR(std::ptr::without_provenance(1)), IMAGE_ICON, size, size, LR_DEFAULTCOLOR) {
                let icon = HICON(icon.0);
                let _ = DrawIconEx(dc, card.left + px(16), middle - size / 2, icon, size, size, 0, None, DI_NORMAL);
                let _ = DestroyIcon(icon);
            }
        }
    }
    let control = paint_button(state, dc, card.right - px(16), middle, &setting.control, colours, hovered);
    let words = RECT { left: card.left + px(16) + size + px(14), top: card.top, right: control.left - px(16), bottom: card.bottom };
    paint_words(state, dc, &words, middle, setting);
    control
}

fn paint_words(state: &App, dc: HDC, words: &RECT, middle: i32, setting: &Setting) {
    let theme = state.theme;
    let px = |v: i32| scale(v, state.dpi);
    unsafe {
        SelectObject(dc, state.fonts.medium.into());
        if setting.detail.is_empty() {
            gfx::text(dc, &setting.title, words, theme.text, DT_LEFT | DT_END_ELLIPSIS);
        } else {
            gfx::text(dc, &setting.title, &RECT { top: middle - px(20), bottom: middle, ..*words }, theme.text, DT_LEFT | DT_END_ELLIPSIS);
            SelectObject(dc, state.fonts.small.into());
            gfx::text(dc, &setting.detail, &RECT { top: middle + px(1), bottom: middle + px(20), ..*words }, theme.secondary, DT_LEFT | DT_END_ELLIPSIS);
        }
    }
}

/// A button, right-aligned at `edge`. Returns where it went.
fn paint_button(state: &App, dc: HDC, edge: i32, middle: i32, control: &Control, colours: &Colours, hovered: bool) -> RECT {
    let theme = state.theme;
    let px = |v: i32| scale(v, state.dpi);
    let Control::Button(label, id, primary) = control else { return RECT::default() };
    unsafe {
        SelectObject(dc, state.fonts.medium.into());
        let width = gfx::text_width(dc, label) + px(28);
        let area = RECT { left: edge - width, top: middle - px(15), right: edge, bottom: middle + px(15) };
        if *primary && id.is_some() {
            gfx::round_rect(dc, &area, px(8), if hovered { theme.accent.mix(theme.background, 0.15) } else { theme.accent });
            gfx::text(dc, label, &area, theme.on_accent, DT_CENTER);
        } else {
            let fill = if hovered && id.is_some() { colours.control.mix(theme.text, 0.06) } else { colours.control };
            gfx::round_rect(dc, &area, px(8), fill);
            super::frame(dc, &area, px(8), colours.edge);
            gfx::text(dc, label, &area, if id.is_some() { theme.text } else { theme.tertiary }, DT_CENTER);
        }
        area
    }
}

/// Paints one setting's row, and returns where its control and any parts of it went.
fn paint_setting(state: &App, dc: HDC, row: &RECT, setting: &Setting, colours: &Colours, hover: Option<Hit>, focused: bool) -> (RECT, Vec<RECT>) {
    let theme = state.theme;
    let px = |v: i32| scale(v, state.dpi);
    if focused {
        ring(state, dc, row, px(10));
    }
    let row_hovered = hover.is_some_and(|h| matches!(h, Hit::Row(k) | Hit::Part(k, _) if k == setting.key)) && live(setting);
    let middle = (row.top + row.bottom) / 2;
    let edge = row.right;
    let back = colours.page;
    let mut parts = Vec::new();
    let control = unsafe {
        match &setting.control {
            Control::Switch(on, _) => {
                let track = RECT { left: edge - px(38), top: middle - px(10), right: edge, bottom: middle + px(10) };
                if *on {
                    let fill = if row_hovered { theme.accent.mix(back, 0.1) } else { theme.accent };
                    gfx::round_rect(dc, &track, px(20), fill);
                    circle(dc, track.right - px(16), middle - px(6), px(12), theme.on_accent, fill);
                } else {
                    let ink = if row_hovered { theme.text } else { theme.secondary };
                    gfx::round_rect(dc, &track, px(20), ink);
                    let inner = RECT { left: track.left + px(1).max(1), top: track.top + px(1).max(1), right: track.right - px(1).max(1), bottom: track.bottom - px(1).max(1) };
                    gfx::round_rect(dc, &inner, px(18), back);
                    circle(dc, track.left + px(5), middle - px(5), px(10), ink, back);
                }
                track
            }
            Control::Choice(value, _) => {
                // A quiet button: the value and a chevron, filled only when pointed at.
                SelectObject(dc, state.fonts.ui.into());
                let width = gfx::text_width(dc, value) + px(36);
                let area = RECT { left: edge - width, top: middle - px(15), right: edge + px(6), bottom: middle + px(15) };
                if row_hovered {
                    gfx::round_rect(dc, &area, px(8), colours.control);
                }
                gfx::text(dc, value, &RECT { left: area.left + px(10), right: area.right - px(26), ..area }, theme.text, DT_LEFT | DT_END_ELLIPSIS);
                let (cx, half) = (area.right - px(16), px(4));
                lines_with(dc, (px(3) / 2).max(1), theme.secondary, &[&[POINT { x: cx - half, y: middle - half / 2 }, POINT { x: cx, y: middle + half / 2 }, POINT { x: cx + half, y: middle - half / 2 }]]);
                area
            }
            Control::Segmented(choices) => {
                SelectObject(dc, state.fonts.ui.into());
                let widths: Vec<i32> = choices.iter().map(|(_, label, _)| gfx::text_width(dc, label) + px(26)).collect();
                let total: i32 = widths.iter().sum::<i32>() + px(2) * (choices.len() as i32 + 1);
                let well = RECT { left: edge - total, top: middle - px(16), right: edge, bottom: middle + px(16) };
                gfx::round_rect(dc, &well, px(9), colours.well);
                super::frame(dc, &well, px(9), colours.edge);
                let mut x = well.left + px(2);
                for (index, ((_, label, on), width)) in choices.iter().zip(&widths).enumerate() {
                    let part = RECT { left: x, top: well.top + px(3), right: x + width, bottom: well.bottom - px(3) };
                    let pointed = hover == Some(Hit::Part(setting.key, index));
                    if *on {
                        gfx::round_rect(dc, &part, px(7), colours.control);
                        if !theme.dark {
                            super::frame(dc, &part, px(7), colours.edge);
                        }
                    }
                    SelectObject(dc, if *on { state.fonts.medium.into() } else { state.fonts.ui.into() });
                    gfx::text(dc, label, &part, if *on || pointed { theme.text } else { theme.secondary }, DT_CENTER);
                    parts.push(part);
                    x += width + px(2);
                }
                well
            }
            Control::Button(..) => paint_button(state, dc, edge, middle, &setting.control, colours, row_hovered),
        }
    };
    let words = RECT { left: row.left, top: row.top, right: control.left - px(24), bottom: row.bottom };
    paint_words(state, dc, &words, middle, setting);
    (control, parts)
}

// --- Mouse and keyboard ---------------------------------------------------------------------

fn hit(state: &App, x: i32, y: i32) -> Option<Hit> {
    let page = state.page.as_ref()?;
    if inside(&page.back, x, y) {
        return Some(Hit::Back);
    }
    if let Some(index) = page.rail.iter().position(|r| inside(r, x, y)) {
        return Some(Hit::Section(index));
    }
    if x < state.px(RAIL) {
        return None;
    }
    let placed = page.at();
    let found = placed.iter().find(|p| inside(&RECT { left: p.row.left - state.px(8), right: p.row.right + state.px(8), ..p.row }, x, y))?;
    if let Some(part) = found.parts.iter().position(|r| inside(r, x, y)) {
        return Some(Hit::Part(found.key, part));
    }
    Some(Hit::Row(found.key))
}

pub fn mouse_move(state: &mut App, x: i32, y: i32) {
    let hover = hit(state, x, y);
    if let Some(page) = state.page.as_mut() {
        if page.hover != hover {
            page.hover = hover;
            super::invalidate(state.hwnd);
        }
    }
}

pub fn mouse_leave(state: &mut App) {
    if let Some(page) = state.page.as_mut() {
        page.hover = None;
    }
    super::invalidate(state.hwnd);
}

pub fn click(state: &mut App, x: i32, y: i32) {
    match hit(state, x, y) {
        Some(Hit::Back) => close(state),
        Some(Hit::Section(index)) => show_section(state, index),
        Some(Hit::Part(key, index)) => {
            focus_on(state, key);
            pick_part(state, key, index);
        }
        Some(Hit::Row(key)) => {
            focus_on(state, key);
            // A segmented control only changes when one of its parts is clicked.
            let lines = lines(state, section(state));
            if settings(&lines).any(|s| s.key == key && !matches!(s.control, Control::Segmented(_))) {
                choose(state, key);
            }
        }
        None => {}
    }
}

fn focus_on(state: &mut App, key: &'static str) {
    if let Some(page) = state.page.as_mut() {
        page.focus = Some(key);
        page.keyboard = false;
    }
}

fn pick_part(state: &mut App, key: &'static str, index: usize) {
    let lines = lines(state, section(state));
    let Some(Control::Segmented(choices)) = settings(&lines).find(|s| s.key == key).map(|s| &s.control) else { return };
    if let Some((id, _, on)) = choices.get(index) {
        if !on {
            command(state, *id);
        }
    }
    super::invalidate(state.hwnd);
}

/// Moves a segmented control's choice one step, for the arrow keys and Space.
fn step_part(state: &mut App, key: &'static str, forward: bool, wrap: bool) {
    let lines = lines(state, section(state));
    let Some(Control::Segmented(choices)) = settings(&lines).find(|s| s.key == key).map(|s| &s.control) else { return };
    let count = choices.len();
    let now = choices.iter().position(|(_, _, on)| *on).unwrap_or(0);
    let next = match (forward, wrap) {
        (true, true) => (now + 1) % count,
        (true, false) => (now + 1).min(count - 1),
        (false, true) => (now + count - 1) % count,
        (false, false) => now.saturating_sub(1),
    };
    pick_part(state, key, next);
}

/// Changes a setting, or opens its choices.
fn choose(state: &mut App, key: &'static str) {
    let lines = lines(state, section(state));
    let Some(setting) = settings(&lines).find(|s| s.key == key) else { return };
    let control = state.page.as_ref().and_then(|page| page.at().into_iter().find(|p| p.key == key).map(|p| p.control));
    match &setting.control {
        Control::Switch(_, id) => command(state, *id),
        Control::Button(_, Some(id), _) => command(state, *id),
        Control::Button(_, None, _) => {}
        Control::Segmented(_) => step_part(state, key, true, true),
        Control::Choice(_, options) => {
            let Some(control) = control else { return };
            let items: Vec<(String, bool)> = options.iter().map(|(_, label, current)| (label.clone(), *current)).collect();
            if let Some(index) = crate::popup::choose(state.hwnd, control, &items, state.theme, state.fonts.ui, state.dpi) {
                command(state, options[index].0);
            }
        }
    }
    super::invalidate(state.hwnd);
}

fn max_scroll(state: &App) -> i32 {
    let Some(page) = state.page.as_ref() else { return 0 };
    (page.content - state.client().bottom).max(0)
}

fn scroll_to(state: &mut App, to: i32) {
    let most = max_scroll(state);
    if let Some(page) = state.page.as_mut() {
        page.scroll = to.clamp(0, most);
    }
    super::invalidate(state.hwnd);
}

pub fn wheel(state: &mut App, delta: i32) {
    let now = state.page.as_ref().map_or(0, |page| page.scroll);
    scroll_to(state, now - delta * state.px(ROW) * 2 / 120);
}

/// Keeps the keyboard's setting on screen.
fn reveal(state: &mut App, key: &'static str) {
    let Some(page) = state.page.as_ref() else { return };
    let Some(placed) = page.at().into_iter().find(|p| p.key == key) else { return };
    let (top, bottom) = (state.px(16), state.client().bottom - state.px(16));
    let scroll = page.scroll;
    if placed.row.top < top {
        scroll_to(state, scroll - (top - placed.row.top));
    } else if placed.row.bottom > bottom {
        scroll_to(state, scroll + (placed.row.bottom - bottom));
    }
}

fn step(state: &mut App, forward: bool) {
    let lines = lines(state, section(state));
    let keys: Vec<&'static str> = settings(&lines).filter(|s| live(s)).map(|s| s.key).collect();
    if keys.is_empty() {
        return;
    }
    let bottom = state.client().bottom;
    let Some(page) = state.page.as_mut() else { return };
    let placed = page.at();
    let at = page.focus.and_then(|key| keys.iter().position(|k| *k == key));
    let next = match (at, page.keyboard) {
        (Some(at), true) => if forward { (at + 1).min(keys.len() - 1) } else { at.saturating_sub(1) },
        // The setting last clicked is where the keyboard starts.
        (Some(at), false) => at,
        // Otherwise the first, or last, setting in view.
        (None, _) => {
            let visible: Vec<usize> = keys.iter().enumerate().filter(|(_, key)| placed.iter().any(|p| p.key == **key && p.row.top >= 0 && p.row.bottom <= bottom)).map(|(index, _)| index).collect();
            let fallback = if forward { 0 } else { keys.len() - 1 };
            if forward { visible.first().copied().unwrap_or(fallback) } else { visible.last().copied().unwrap_or(fallback) }
        }
    };
    page.focus = Some(keys[next]);
    page.keyboard = true;
    super::invalidate(state.hwnd);
    reveal(state, keys[next]);
}

/// The page's keys. Returns true if it took the key.
pub fn key(state: &mut App, key: VIRTUAL_KEY, ctrl: bool, shift: bool) -> bool {
    let page_height = state.client().bottom;
    let scroll = state.page.as_ref().map_or(0, |page| page.scroll);
    let focus = state.page.as_ref().and_then(|page| page.focus.filter(|_| page.keyboard));
    match key {
        VK_ESCAPE => close(state),
        VK_BACK if !ctrl => close(state),
        // Ctrl+Tab and Ctrl+Page Up/Down change page, as tabs do.
        VK_TAB | VK_NEXT if ctrl && !(key == VK_TAB && shift) => show_section(state, (section(state) + 1) % PAGES.len()),
        VK_TAB | VK_PRIOR if ctrl => show_section(state, (section(state) + PAGES.len() - 1) % PAGES.len()),
        VK_TAB => step(state, !shift),
        VK_DOWN if !ctrl => step(state, true),
        VK_UP if !ctrl => step(state, false),
        VK_LEFT | VK_RIGHT if !ctrl => {
            if let Some(key_name) = focus {
                step_part(state, key_name, key == VK_RIGHT, false);
            }
        }
        VK_SPACE | VK_RETURN if !ctrl => {
            if let Some(key) = focus {
                reveal(state, key);
                choose(state, key);
            }
        }
        VK_NEXT => scroll_to(state, scroll + page_height * 9 / 10),
        VK_PRIOR => scroll_to(state, scroll - page_height * 9 / 10),
        VK_HOME if !shift => scroll_to(state, 0),
        VK_END if !shift => scroll_to(state, i32::MAX),
        // Ctrl+, again: it's already open.
        VK_OEM_COMMA if ctrl => {}
        _ => return false,
    }
    true
}
