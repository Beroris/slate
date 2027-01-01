//! One open document: a note from the library or a file from disk, in a tab.
//!
//! A note is saved as Markdown but shows as what it means: typing `**bold**`, `# ` or `- ` turns
//! the marks into bold, a heading or a bullet, and they're written back as Markdown when the note
//! is saved, a moment after typing stops. With that switched off, the Markdown shows as it is.
//!
//! A file shows exactly what's in it, in colour, with line numbers, and is written back to where it
//! came from only when it's saved, in the encoding and with the line endings it had.
//!
//! Both sit in a RichEdit control, one per tab, so each keeps its own undo history and the memory
//! goes when the tab closes. A bar along the bottom shows the Vim mode, where the caret is and, for
//! files, the encoding, line endings, language and indentation, each of which can be clicked.

use crate::gfx::{self, Rgb};
use crate::saver::{SaveQueue, WM_NOTE_SAVED};
use crate::theme::Theme;
use crate::util::{SendHwnd, key_held, scale, wide};
use slate_core::markdown::{self as md, Look, Tone};
use slate_core::rich_text::{self as rt, Block, Flag, RichLine, Style as RStyle};
use slate_core::settings::{FileStamp, Settings};
use slate_core::syntax::{self, Language};
use slate_core::text_file::{self, Decoded, Encoding, LineEnding, StandIns};
use slate_core::vim_text::{Buffer, Env, Key, Mode, Place, Request, Vim};
use std::collections::HashMap;
use std::time::{Instant, SystemTime};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Controls::RichEdit::*;
use windows::Win32::UI::Controls::{
    EM_CHARFROMPOS, EM_EMPTYUNDOBUFFER, EM_GETFIRSTVISIBLELINE, EM_GETLINECOUNT, EM_GETRECT, EM_LINEINDEX, EM_LINESCROLL, EM_POSFROMCHAR, EM_REPLACESEL, EM_SCROLLCARET, EM_SETRECT,
    EM_UNDO, NMHDR, SetWindowTheme,
};
use windows::Win32::UI::Controls::Dialogs::{FR_DOWN, FR_MATCHCASE, FR_WHOLEWORD};
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::Shell::{DragAcceptFiles, ShellExecuteW};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{BSTR, Interface, PCWSTR, w};

const TIMER_AUTOSAVE: usize = 1;
const TIMER_STYLE: usize = 2;
const TIMER_RESTYLE: usize = 3;
const AUTOSAVE_MS: u32 = 400;
/// Restyles the lines that changed, once the change that's going on is finished.
const WM_DOC_RESTYLE: u32 = WM_APP + 41;
/// The screen refreshed, while the view is gliding.
const WM_DOC_FRAME: u32 = WM_APP + 42;
/// To the main window: a document's title or saved state changed. `wparam` is its window.
pub const WM_DOC_STATE: u32 = WM_APP + 60;
/// To the main window: Vim asked to close the document.
pub const WM_DOC_CLOSE: u32 = WM_APP + 61;
/// To the main window: Vim asked to save the document.
pub const WM_DOC_SAVE: u32 = WM_APP + 62;
/// To the main window: files were dropped on a document. `lparam` is the HDROP.
pub const WM_DOC_DROP: u32 = WM_APP + 63;
const STATUS_DIP: i32 = 30;
/// Lines longer than this are hard to read, so a wide window centres a column of prose.
const MAX_PROSE_DIP: i32 = 720;
/// Bigger than this, a file isn't coloured, so typing stays instant.
const COLOUR_LIMIT: usize = 4 * 1024 * 1024;
/// Bigger than this, colours are worked out a moment after typing stops rather than at once.
const QUICK_LIMIT: usize = 256 * 1024;
/// Lines coloured at once while the rest is done in the background.
const STYLE_CHUNK: usize = 600;
const CLASS: PCWSTR = w!("SlateDocument");

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Kind {
    Note { id: i64 },
    /// A file, or one not saved anywhere yet.
    File { path: Option<String> },
}

/// How a file was stored, so saving puts it back the same way.
#[derive(Clone, Debug)]
pub struct FileFacts {
    pub encoding: Encoding,
    pub line_ending: LineEnding,
    pub mixed_endings: bool,
    pub lossy: bool,
    pub language: Language,
    /// The file on disk as last read or written, to notice when something else changes it.
    pub stamp: Option<Stamp>,
}

impl Default for FileFacts {
    fn default() -> Self {
        FileFacts { encoding: Encoding::Utf8, line_ending: LineEnding::NATIVE, mixed_endings: false, lossy: false, language: Language::Plain, stamp: None }
    }
}

pub struct Context {
    pub main: HWND,
    pub saver: SaveQueue,
    pub theme: Theme,
    pub settings: Settings,
}

/// When a file was last modified, and its length.
pub type Stamp = (SystemTime, u64);

/// How the text of a new document arrives.
pub enum Content<'a> {
    Note(&'a str),
    /// A file's text, and its stamp from just before it was read.
    File(Decoded, Option<Stamp>),
    Empty,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum SaveState {
    Saved,
    Saving,
    Failed,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum StatusItem {
    Encoding,
    LineEnding,
    Language,
    Indent,
}

/// What's shown in a tab.
#[derive(Clone, Debug)]
pub struct Info {
    pub title: String,
    /// A file with changes not yet written, or a note whose save failed.
    pub dirty: bool,
    pub failed: bool,
}

struct Doc {
    kind: Kind,
    facts: FileFacts,
    edit: HWND,
    /// What's shown in place of characters the control can't hold.
    stand_ins: StandIns,
    font: HFONT,
    status_font: HFONT,
    gutter_font: HFONT,
    /// The text changed since it was last saved.
    dirty: bool,
    save_state: SaveState,
    original_edit_proc: isize,
    self_handle: SendHwnd,
    main: HWND,
    saver: SaveQueue,
    theme: Theme,
    settings: Settings,
    tom: Option<ITextDocument>,
    /// A note shows formatting instead of Markdown.
    formatted: bool,
    /// Markdown files and notes read as prose: the interface typeface in a centred column.
    prose: bool,
    styler: Styler,
    styling: bool,
    /// A typed character is on its way into the text.
    typing: bool,
    /// Something other than plain typing changed the text since the last restyle, so any line may
    /// have become another kind.
    check_kinds: bool,
    restyle_posted: bool,
    /// How far down the text was scrolled when the main window was last told.
    seen_scroll: i32,
    /// Lines whose colours are still to be put on, for long files coloured in the background.
    pending: Vec<bool>,
    pending_count: usize,
    /// Too big to colour.
    plain: bool,
    /// The text as of the last change, with `\n` between lines.
    text: String,
    words: usize,
    lines: usize,
    vim: Option<Vim>,
    /// Where Vim's caret is, in characters, outside Insert mode.
    caret: usize,
    /// The selection last set here, to tell when the pointer or the control moved it.
    shown: (i32, i32),
    /// A key handled when it went down shouldn't type its character too.
    swallow_char: bool,
    /// Indentation: a tab's width, and whether Tab puts in spaces.
    tab_size: u8,
    spaces: bool,
    title: String,
    status_hits: Vec<(RECT, StatusItem)>,
    /// The status bar item under the pointer.
    status_hover: Option<StatusItem>,
    /// A message in the status bar until the next change, such as "Reloaded".
    notice: Option<String>,
    /// Counts changes, so a backup is written only when there's something new.
    edits: u64,
    /// A wheel scroll still gliding to where it's going.
    glide: Option<Glide>,
}

fn doc_state(hwnd: HWND) -> Option<&'static mut Doc> {
    unsafe { (GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut Doc).as_mut() }
}

impl Doc {
    fn is_note(&self) -> bool {
        matches!(self.kind, Kind::Note { .. })
    }

    fn modal(&self) -> bool {
        self.vim.as_ref().is_some_and(|vim| vim.mode() != Mode::Insert || vim.prompt().is_some())
    }

    fn text_size(&self) -> f32 {
        (if self.prose { self.settings.note_text_size } else { self.settings.code_text_size }) as f32
    }

    fn page_lines(&self) -> usize {
        let mut rect = RECT::default();
        unsafe {
            let _ = GetClientRect(self.edit, &mut rect);
        }
        let dpi = unsafe { GetDpiForWindow(self.edit) };
        let line = (scale(self.text_size() as i32, dpi) as f32 * if self.prose { 1.45 } else { 1.3 } * zoom(self.edit) as f32 / 100.0).max(1.0);
        ((rect.bottom - rect.top) as f32 / line).max(1.0) as usize
    }

    /// The note as Markdown, or the file's text.
    fn body(&self) -> String {
        let text = if self.formatted { rt::to_markdown(&read_lines(self)) } else { read_text(self.edit) };
        self.stand_ins.take_out(text)
    }

    /// Hands a note to the saver. Files are saved only when asked.
    fn save_note_now(&mut self) {
        unsafe {
            let _ = KillTimer(Some(self.self_handle.hwnd()), TIMER_AUTOSAVE);
        }
        let Kind::Note { id } = self.kind else { return };
        if !self.dirty {
            return;
        }
        self.dirty = false;
        let started = Instant::now();
        let body = self.body();
        crate::util::trace_since("note read for saving", started);
        self.title = note_title(&body);
        self.save_state = SaveState::Saving;
        if !self.saver.save(id, body, self.self_handle) {
            self.save_state = SaveState::Failed;
        }
        self.tell_main();
    }

    fn tell_main(&self) {
        unsafe {
            let _ = PostMessageW(Some(self.main), WM_DOC_STATE, WPARAM(self.self_handle.hwnd().0 as usize), LPARAM(0));
        }
    }
}

fn note_title(body: &str) -> String {
    let title = slate_data::title_from_body(body);
    if title.is_empty() { "Untitled note".to_string() } else { title }
}

fn file_title(kind: &Kind) -> String {
    match kind {
        Kind::File { path: Some(path) } => crate::util::file_name(path),
        _ => "Untitled".to_string(),
    }
}

// --- Text and positions -------------------------------------------------------------------
//
// RichEdit counts in UTF-16 units and ends each paragraph with one `\r`. The text here has `\n`
// in its place, so positions line up one for one.

fn text_length(edit: HWND) -> usize {
    unsafe {
        let length = GETTEXTLENGTHEX { flags: GTL_NUMCHARS | GTL_PRECISE, codepage: 1200 };
        SendMessageW(edit, EM_GETTEXTLENGTHEX, Some(WPARAM(&length as *const _ as usize)), None).0.max(0) as usize
    }
}

fn read_text(edit: HWND) -> String {
    unsafe {
        let units = text_length(edit);
        let mut buffer = vec![0u16; units + 1];
        let request = GETTEXTEX {
            cb: (buffer.len() * 2) as u32,
            flags: GT_DEFAULT,
            codepage: 1200,
            lpDefaultChar: windows::core::PCSTR::null(),
            lpUsedDefChar: std::ptr::null_mut(),
        };
        let copied = SendMessageW(edit, EM_GETTEXTEX, Some(WPARAM(&request as *const _ as usize)), Some(LPARAM(buffer.as_mut_ptr() as isize))).0.max(0) as usize;
        buffer.truncate(copied.min(units));
        for unit in &mut buffer {
            if *unit == b'\r' as u16 {
                *unit = b'\n' as u16;
            }
        }
        String::from_utf16_lossy(&buffer)
    }
}

fn set_text(edit: HWND, text: &str) {
    let value = wide(&text.replace('\n', "\r"));
    unsafe {
        let _ = SetWindowTextW(edit, PCWSTR(value.as_ptr()));
    }
}

fn get_sel(edit: HWND) -> (i32, i32) {
    let mut range = CHARRANGE::default();
    unsafe {
        SendMessageW(edit, EM_EXGETSEL, None, Some(LPARAM(&mut range as *mut _ as isize)));
    }
    (range.cpMin, range.cpMax)
}

fn set_sel(edit: HWND, from: i32, to: i32) {
    let range = CHARRANGE { cpMin: from, cpMax: to };
    unsafe {
        SendMessageW(edit, EM_EXSETSEL, None, Some(LPARAM(&range as *const _ as isize)));
    }
}

fn units_at(text: &str, chars: usize) -> i32 {
    text.chars().take(chars).map(|c| c.len_utf16() as i32).sum()
}

fn chars_at(text: &str, units: i32) -> usize {
    let mut seen = 0;
    for (index, c) in text.chars().enumerate() {
        if seen >= units {
            return index;
        }
        seen += c.len_utf16() as i32;
    }
    text.chars().count()
}

fn units(text: &str) -> i32 {
    text.encode_utf16().count() as i32
}

/// Replaces UTF-16 units `from..to` with `text`, as one step that undo takes back.
fn replace(edit: HWND, from: i32, to: i32, text: &str) {
    set_sel(edit, from, to);
    let value = wide(&text.replace('\n', "\r"));
    unsafe {
        SendMessageW(edit, EM_REPLACESEL, Some(WPARAM(1)), Some(LPARAM(value.as_ptr() as isize)));
    }
}

/// Replaces characters `range` with `text`, then selects `select`, in characters of the new text.
fn apply(edit: HWND, range: (usize, usize), text: &str, select: (usize, usize)) {
    let current = read_text(edit);
    replace(edit, units_at(&current, range.0), units_at(&current, range.1), text);
    let updated = read_text(edit);
    set_sel(edit, units_at(&updated, select.0), units_at(&updated, select.1));
    unsafe {
        SendMessageW(edit, EM_SCROLLCARET, None, None);
    }
}

/// The selection in characters, with the text.
fn selection(state: &Doc) -> (String, usize, usize) {
    let text = read_text(state.edit);
    let (from, to) = get_sel(state.edit);
    let (a, b) = (chars_at(&text, from), chars_at(&text, to));
    (text, a.min(b), a.max(b))
}

/// The lines the selection touches, as characters from the first line's start to the last one's
/// end, not counting its line break.
fn line_block(chars: &[char], from: usize, to: usize) -> (usize, usize) {
    let start = chars[..from.min(chars.len())].iter().rposition(|c| *c == '\n').map_or(0, |i| i + 1);
    // A selection that ends at the start of a line doesn't take that line in.
    let last = if to > from && to > 0 && chars.get(to - 1) == Some(&'\n') { to - 1 } else { to };
    let end = chars[last.min(chars.len())..].iter().position(|c| *c == '\n').map_or(chars.len(), |i| last + i);
    (start, end.max(start))
}

fn count_words(text: &str) -> usize {
    text.split_whitespace().filter(|word| word.chars().any(char::is_alphanumeric)).count()
}

fn zoom(edit: HWND) -> i32 {
    let (mut numerator, mut denominator) = (0i32, 0i32);
    unsafe {
        SendMessageW(edit, EM_GETZOOM, Some(WPARAM(&mut numerator as *mut _ as usize)), Some(LPARAM(&mut denominator as *mut _ as isize)));
    }
    if numerator <= 0 || denominator <= 0 { 100 } else { (numerator * 100 + denominator / 2) / denominator }
}

/// The paragraph (line) a unit is in, counted from 0, and where that paragraph starts.
fn paragraph_of(tom: &ITextDocument, unit: i32) -> (usize, i32) {
    unsafe {
        let Ok(range) = tom.Range(unit, unit) else { return (0, 0) };
        let index = range.GetIndex(tomParagraph.0).unwrap_or(1).max(1) as usize - 1;
        let _ = range.StartOf(tomParagraph.0, 0);
        (index, range.GetStart().unwrap_or(0))
    }
}

// --- Styling ------------------------------------------------------------------------------

#[derive(Default)]
struct Styler {
    lines: Vec<(String, md::Line)>,
    /// Where each of `lines` starts, in units.
    starts: Vec<i32>,
    fonts: HashMap<Look, ITextFont>,
    paras: HashMap<u8, ITextPara>,
    /// With formatting on: each line's text and kind, as of the last restyle.
    rich: Vec<(String, Block)>,
    block_paras: HashMap<Block, ITextPara>,
}

/// How much bigger each heading level is than body text.
const HEADING_SCALE: [f32; 7] = [1.0, 1.6, 1.36, 1.18, 1.06, 1.0, 1.0];
/// Room above a heading, as a fraction of the text size.
const HEADING_SPACE: [f32; 7] = [0.0, 0.9, 0.75, 0.55, 0.45, 0.35, 0.35];

impl Styler {
    fn clear(&mut self) {
        *self = Styler::default();
    }

    fn font(&mut self, tom: &ITextDocument, look: Look, theme: &Theme, size: f32, base_face: &str) -> Option<ITextFont> {
        if let Some(font) = self.fonts.get(&look) {
            return Some(font.clone());
        }
        unsafe {
            let font = tom.Range(0, 0).ok()?.GetFont().ok()?.GetDuplicate().ok()?;
            let face = if look.code { gfx::mono_face() } else { base_face };
            let flag = |on: bool| if on { tomTrue.0 } else { tomFalse.0 };
            let mut points = size * 0.75 * HEADING_SCALE[look.heading.min(6) as usize];
            if look.code && base_face != gfx::mono_face() {
                points *= 0.92;
            }
            let _ = font.SetName(&BSTR::from(face));
            let _ = font.SetSize(points);
            let _ = font.SetBold(flag(look.bold));
            let _ = font.SetItalic(flag(look.italic));
            let _ = font.SetStrikeThrough(flag(look.strike));
            let _ = font.SetUnderline(if look.underline { tomSingle.0 } else { tomNone.0 });
            let _ = font.SetForeColor(theme.tone(look.tone).colorref().0 as i32);
            let back = if look.code && !theme.high_contrast && base_face != gfx::mono_face() { theme.code_back().colorref().0 as i32 } else { tomAutoColor.0 };
            let _ = font.SetBackColor(back);
            self.fonts.insert(look, font.clone());
            Some(font)
        }
    }

    fn para(&mut self, tom: &ITextDocument, heading: u8, size: f32, prose: bool) -> Option<ITextPara> {
        if let Some(para) = self.paras.get(&heading) {
            return Some(para.clone());
        }
        unsafe {
            let para = tom.Range(0, 0).ok()?.GetPara().ok()?.GetDuplicate().ok()?;
            let _ = para.SetLineSpacing(tomLineSpaceMultiple.0, if prose { 1.18 } else { 1.08 });
            let _ = para.SetSpaceBefore(size * 0.75 * HEADING_SPACE[heading.min(6) as usize]);
            let _ = para.SetSpaceAfter(if heading > 0 { size * 0.75 * 0.2 } else { 0.0 });
            self.paras.insert(heading, para.clone());
            Some(para)
        }
    }

    /// How a kind of paragraph is laid out, marked with its kind.
    fn block_para(&mut self, tom: &ITextDocument, block: Block, size: f32) -> Option<ITextPara> {
        if let Some(para) = self.block_paras.get(&block) {
            return Some(para.clone());
        }
        let points = size * 0.75;
        unsafe {
            let para = tom.Range(0, 0).ok()?.GetPara().ok()?.GetDuplicate().ok()?;
            let _ = para.SetStyle(block_tag(block));
            let _ = para.SetLineSpacing(tomLineSpaceMultiple.0, 1.18);
            let (before, after, left) = match block {
                Block::Heading(level) => (points * HEADING_SPACE[level.min(6) as usize], points * 0.2, 0.0),
                Block::Quote => (0.0, 0.0, points * 1.1),
                Block::Code => (0.0, 0.0, points * 0.5),
                Block::Text => (0.0, 0.0, 0.0),
            };
            let _ = para.SetSpaceBefore(before);
            let _ = para.SetSpaceAfter(after);
            let _ = para.SetIndents(0.0, left, 0.0);
            self.block_paras.insert(block, para.clone());
            Some(para)
        }
    }
}

/// Puts on a formatted line what its kind makes it look like: size, colour, a heading's weight,
/// code's background, links, list marks and done tasks. Bold, italic and so on are the user's and
/// stay as they are.
fn style_line(styler: &mut Styler, tom: &ITextDocument, start: i32, line: &str, block: Block, theme: &Theme, size: f32) {
    let length = units(line);
    let body = size * 0.75;
    let (points, tone) = match block {
        Block::Heading(level) => (body * HEADING_SCALE[level.min(6) as usize], Tone::Text),
        Block::Quote => (body, Tone::Muted),
        Block::Code => (body * 0.92, Tone::Text),
        Block::Text => (body, Tone::Text),
    };
    let back = |color: Option<Rgb>| match color {
        Some(color) if !theme.high_contrast => color.colorref().0 as i32,
        _ => tomAutoColor.0,
    };
    let font_of = |from: i32, to: i32| unsafe { tom.Range(from, to).and_then(|r| r.GetFont()).ok() };
    unsafe {
        if let (Ok(range), Some(para)) = (tom.Range(start, start), styler.block_para(tom, block, size)) {
            let _ = range.SetPara(&para);
        }
        if let Some(font) = font_of(start, start + length + 1) {
            let _ = font.SetSize(points);
            let _ = font.SetForeColor(theme.tone(tone).colorref().0 as i32);
            let _ = font.SetUnderline(tomNone.0);
            let _ = font.SetBackColor(back((block == Block::Code).then(|| theme.code_back())));
            match block {
                Block::Heading(_) => {
                    let _ = font.SetBold(tomTrue.0);
                }
                Block::Code => set_flags(&font, RStyle::default()),
                _ => {}
            }
            if block == Block::Code {
                let _ = font.SetName(&BSTR::from(gfx::mono_face()));
            }
        }
        // The line's end carries plain text on, so an empty line types plainly.
        if let Some(mark) = font_of(start + length, start + length + 1) {
            if !matches!(block, Block::Heading(_)) {
                let _ = mark.SetBold(tomFalse.0);
            }
            let _ = mark.SetItalic(tomFalse.0);
            let _ = mark.SetStrikeThrough(tomFalse.0);
            if block != Block::Code {
                let _ = mark.SetName(&BSTR::from(gfx::ui_face()));
            }
        }
        if block == Block::Code {
            return;
        }
        for_runs(tom, start, start + length, |_, _, font| {
            let face = font.GetName().map(|name| name.to_string()).unwrap_or_default();
            if face == gfx::mono_face() {
                let _ = font.SetBackColor(back(Some(theme.code_back())));
                let _ = font.SetSize(points * 0.92);
            } else if face == gfx::box_face() && face != gfx::ui_face() {
                // Text typed beside a task's box, or left when it stopped being one, takes after
                // the box. The box itself gets its face back below.
                let _ = font.SetName(&BSTR::from(gfx::ui_face()));
                let _ = font.SetSpacing(0.0);
            }
        });
        if block == Block::Text {
            if let Some(item) = rt::item(line) {
                let at = |index: usize| start + units_at(line, index);
                let (mark_tone, done) = match item.kind {
                    rt::ItemKind::Task { done: true } => (Tone::Accent, true),
                    _ => (Tone::Muted, false),
                };
                if let Some(font) = font_of(at(item.indent), at(item.content)) {
                    let _ = font.SetForeColor(theme.tone(mark_tone).colorref().0 as i32);
                    let _ = font.SetStrikeThrough(tomFalse.0);
                }
                if matches!(item.kind, rt::ItemKind::Task { .. }) {
                    if let Some(font) = font_of(at(item.indent), at(item.indent + 1)) {
                        let _ = font.SetName(&BSTR::from(gfx::box_face()));
                        let _ = font.SetSpacing(points * 0.12);
                    }
                    if let Some(font) = font_of(at(item.content), start + length) {
                        let _ = font.SetStrikeThrough(if done { tomTrue.0 } else { tomFalse.0 });
                        if done {
                            let _ = font.SetForeColor(theme.tone(Tone::Marker).colorref().0 as i32);
                        }
                    }
                }
            }
        }
        for (from, to) in rt::links(line) {
            if let Some(font) = font_of(start + units_at(line, from), start + units_at(line, to)) {
                let _ = font.SetUnderline(tomSingle.0);
                let _ = font.SetForeColor(theme.tone(Tone::Link).colorref().0 as i32);
            }
        }
    }
}

/// Restyles a formatted note's lines whose text or kind changed, or all of them.
fn restyle_formatted(state: &mut Doc, text: String, all: bool) {
    let Some(tom) = state.tom.clone() else { return };
    let check_kinds = std::mem::take(&mut state.check_kinds);
    // Asking the control what kind every line is takes far longer than anything else here. After
    // plain typing within a line, no other line can have changed kind, so only that one is asked.
    let typed_only = !all && !check_kinds && state.styler.rich.len() == state.lines;
    let mut changed: Vec<(usize, i32)> = Vec::new();
    let mut at = 0;
    if typed_only {
        for (index, line) in text.split('\n').enumerate() {
            let entry = &mut state.styler.rich[index];
            if entry.0 != line {
                *entry = (line.to_string(), block_at(&tom, at));
                changed.push((index, at));
            }
            at += units(line) + 1;
        }
    } else {
        let mut starts = Vec::with_capacity(state.lines);
        let lines: Vec<(String, Block)> = text
            .split('\n')
            .map(|line| {
                starts.push(at);
                let entry = (line.to_string(), block_at(&tom, at));
                at += units(line) + 1;
                entry
            })
            .collect();
        let (first, end) = if all { (0, lines.len()) } else { changed_range(&state.styler.rich, &lines) };
        changed.extend((first..end).map(|index| (index, starts[index])));
        state.styler.rich = lines;
    }
    state.text = text;
    if !changed.is_empty() {
        let size = state.text_size();
        let theme = state.theme;
        state.styling = true;
        unsafe {
            let _ = tom.Undo(tomSuspend.0);
            let _ = tom.Freeze();
            for (index, start) in changed {
                let (line, block) = state.styler.rich[index].clone();
                style_line(&mut state.styler, &tom, start, &line, block, &theme, size);
            }
            let _ = tom.Unfreeze();
            let _ = tom.Undo(tomResume.0);
        }
        state.styling = false;
    }
}

/// The lines `first..end` of `new` that differ from `old`, matching from both ends.
fn changed_range<T: PartialEq>(old: &[T], new: &[T]) -> (usize, usize) {
    let mut first = 0;
    while first < old.len() && first < new.len() && old[first] == new[first] {
        first += 1;
    }
    let mut tail = 0;
    while tail < old.len() - first && tail < new.len() - first && old[old.len() - 1 - tail] == new[new.len() - 1 - tail] {
        tail += 1;
    }
    (first, new.len() - tail)
}

/// Plain lines: one stretch of ordinary text each.
fn plain_lines(text: &str) -> Vec<md::Line> {
    text.split('\n')
        .map(|line| {
            let units = line.encode_utf16().count() as u32;
            let runs = if units == 0 { Vec::new() } else { vec![md::Run { start: 0, end: units, look: Look::default() }] };
            md::Line { runs, heading: 0 }
        })
        .collect()
}

/// Gives every line that changed since last time its look. `all` does every line. Long files get
/// the lines on screen at once and the rest in the background.
fn restyle(hwnd: HWND, all: bool) {
    let Some(state) = doc_state(hwnd) else { return };
    state.restyle_posted = false;
    let started = Instant::now();
    unsafe {
        let _ = KillTimer(Some(hwnd), TIMER_RESTYLE);
    }
    if state.plain {
        state.lines = line_count(state);
        return;
    }
    let text = read_text(state.edit);
    if state.prose {
        state.words = count_words(&text);
    }
    state.lines = text.bytes().filter(|b| *b == b'\n').count() + 1;
    if state.formatted {
        restyle_formatted(state, text, all);
        crate::util::trace_since("note styled", started);
        return;
    }
    let looks = match (state.is_note(), state.facts.language) {
        (true, _) => md::highlight(&text),
        (false, Language::Plain) => plain_lines(&text),
        (false, language) => syntax::highlight(language, &text),
    };
    let lines: Vec<(String, md::Line)> = text.split('\n').map(str::to_string).zip(looks).collect();
    state.text = text;
    let (first, end) = if all || state.styler.lines.is_empty() { (0, lines.len()) } else { changed_range(&state.styler.lines, &lines) };
    // Carry the "still to colour" marks over to the new lines.
    let old_pending = std::mem::take(&mut state.pending);
    let old_len = state.styler.lines.len();
    let mut pending = Vec::with_capacity(lines.len());
    for index in 0..lines.len() {
        let waiting = if index < first {
            old_pending.get(index).copied().unwrap_or(true)
        } else if index < end {
            true
        } else {
            let from_end = lines.len() - index;
            old_len.checked_sub(from_end).and_then(|old| old_pending.get(old).copied()).unwrap_or(true)
        };
        pending.push(waiting);
    }
    state.pending_count = pending.iter().filter(|p| **p).count();
    state.pending = pending;
    let mut at = 0i32;
    state.styler.starts = lines
        .iter()
        .map(|(line, _)| {
            let start = at;
            at += units(line) + 1;
            start
        })
        .collect();
    state.styler.lines = lines;
    style_visible(hwnd);
    crate::util::trace_since("file styled", started);
}

/// The lines on screen, with a margin.
fn visible_lines(state: &Doc) -> (usize, usize) {
    let Some(tom) = state.tom.as_ref() else { return (0, 0) };
    unsafe {
        let first_display = SendMessageW(state.edit, EM_GETFIRSTVISIBLELINE, None, None).0 as i32;
        let first_unit = SendMessageW(state.edit, EM_LINEINDEX, Some(WPARAM(first_display as usize)), None).0 as i32;
        let mut rect = RECT::default();
        let _ = GetClientRect(state.edit, &mut rect);
        let point = POINTL { x: rect.right - 1, y: rect.bottom - 1 };
        let last_unit = SendMessageW(state.edit, EM_CHARFROMPOS, None, Some(LPARAM(&point as *const _ as isize))).0 as i32;
        let (first, _) = paragraph_of(tom, first_unit.max(0));
        let (last, _) = paragraph_of(tom, last_unit.max(first_unit));
        (first.saturating_sub(40), last + 40)
    }
}

/// Colours the waiting lines on screen, then sets a timer for the rest.
fn style_visible(hwnd: HWND) {
    let Some(state) = doc_state(hwnd) else { return };
    if state.pending_count == 0 {
        return;
    }
    let (from, to) = visible_lines(state);
    style_pending(state, from..to.min(state.pending.len()), usize::MAX, None);
    if state.pending_count > 0 {
        unsafe {
            let _ = SetTimer(Some(hwnd), TIMER_STYLE, 1, None);
        }
    }
}

/// Colours up to `budget` waiting lines in `range`, stopping early at `until`. Returns how many it did.
fn style_pending(state: &mut Doc, range: std::ops::Range<usize>, budget: usize, until: Option<Instant>) -> usize {
    let Some(tom) = state.tom.clone() else { return 0 };
    let waiting: Vec<usize> = range.filter(|&i| state.pending.get(i).copied().unwrap_or(false)).take(budget).collect();
    if waiting.is_empty() {
        return 0;
    }
    let size = state.text_size();
    let theme = state.theme;
    let base = if state.prose { gfx::ui_face() } else { gfx::mono_face() };
    let prose = state.prose;
    state.styling = true;
    let mut done = 0;
    unsafe {
        let _ = tom.Undo(tomSuspend.0);
        let _ = tom.Freeze();
        for &index in &waiting {
            if until.is_some_and(|until| Instant::now() >= until) {
                break;
            }
            let (line, look) = state.styler.lines[index].clone();
            let start = state.styler.starts[index];
            for run in &look.runs {
                if let (Ok(range), Some(font)) = (tom.Range(start + run.start as i32, start + run.end as i32), state.styler.font(&tom, run.look, &theme, size, base)) {
                    let _ = range.SetFont(&font);
                }
            }
            // The line's break takes its last look, so typing at the end carries on in it.
            let mark_look = look.runs.last().map(|r| r.look).filter(|l| l.tone == Tone::Text || l.heading > 0).unwrap_or_default();
            let mark_look = Look { tone: Tone::Text, underline: false, strike: false, ..mark_look };
            let length = units(&line);
            if let (Ok(range), Some(font)) = (tom.Range(start + length, start + length + 1), state.styler.font(&tom, mark_look, &theme, size, base)) {
                let _ = range.SetFont(&font);
            }
            if let (Ok(range), Some(para)) = (tom.Range(start, start), state.styler.para(&tom, look.heading, size, prose)) {
                let _ = range.SetPara(&para);
            }
            state.pending[index] = false;
            done += 1;
        }
        let _ = tom.Unfreeze();
        let _ = tom.Undo(tomResume.0);
    }
    state.styling = false;
    state.pending_count -= done;
    done
}

fn line_count(state: &Doc) -> usize {
    let Some(tom) = state.tom.as_ref() else { return 1 };
    let end = text_length(state.edit) as i32;
    paragraph_of(tom, end).0 + 1
}

// --- Formatting as you type -----------------------------------------------------------------
//
// With formatting on, the control holds the note as it shows: no Markdown marks, with bold,
// italic, strikethrough and code as real formatting, and each paragraph's kind (heading, quote or
// code block) kept as its paragraph style. What the kind makes it look like, such as a heading's
// size, is put on by `restyle` and left out when the note is written back as Markdown.

/// The paragraph style that marks a block: Windows' built-in heading styles, and two more.
fn block_tag(block: Block) -> i32 {
    match block {
        Block::Text => -1,
        Block::Heading(level) => -1 - level.clamp(1, 6) as i32,
        Block::Quote => -9,
        Block::Code => -10,
    }
}

fn tag_block(tag: i32) -> Block {
    match tag {
        -7..=-2 => Block::Heading((-1 - tag) as u8),
        -9 => Block::Quote,
        -10 => Block::Code,
        _ => Block::Text,
    }
}

fn block_at(tom: &ITextDocument, unit: i32) -> Block {
    unsafe { tom.Range(unit, unit).and_then(|r| r.GetPara()).and_then(|p| p.GetStyle()).map(tag_block).unwrap_or_default() }
}

fn is_mono(font: &ITextFont) -> bool {
    unsafe { font.GetName().is_ok_and(|name| name == gfx::mono_face()) }
}

/// Calls `each` for every stretch of one formatting in units `from..to`.
fn for_runs(tom: &ITextDocument, from: i32, to: i32, mut each: impl FnMut(i32, i32, &ITextFont)) {
    let mut at = from;
    while at < to {
        unsafe {
            let Ok(range) = tom.Range(at, at) else { return };
            let _ = range.MoveEnd(tomCharFormat.0, 1);
            let end = range.GetEnd().unwrap_or(to).min(to);
            let end = if end <= at { at + 1 } else { end };
            if let Ok(font) = tom.Range(at, end).and_then(|r| r.GetFont()) {
                each(at, end, &font);
            }
            at = end;
        }
    }
}

/// A line as it shows, with its formatting. `start` is where it starts, in units.
fn read_line(tom: &ITextDocument, start: i32, line: &str) -> RichLine {
    let block = block_at(tom, start);
    let chars: Vec<char> = line.chars().collect();
    let mut styles = vec![RStyle::default(); chars.len()];
    if block != Block::Code && !chars.is_empty() {
        // Which character each unit belongs to.
        let owner: Vec<usize> = chars.iter().enumerate().flat_map(|(index, c)| std::iter::repeat_n(index, c.len_utf16())).collect();
        for_runs(tom, start, start + owner.len() as i32, |from, to, font| unsafe {
            let style = RStyle {
                bold: font.GetBold().is_ok_and(|v| v == tomTrue.0),
                italic: font.GetItalic().is_ok_and(|v| v == tomTrue.0),
                strike: font.GetStrikeThrough().is_ok_and(|v| v == tomTrue.0),
                code: is_mono(font),
            };
            for unit in from..to {
                if let Some(&index) = owner.get((unit - start) as usize) {
                    styles[index] = style;
                }
            }
        });
    }
    RichLine::from_styles(block, &chars, &styles)
}

/// Every line of the note as it shows.
fn read_lines(state: &Doc) -> Vec<RichLine> {
    let text = read_text(state.edit);
    let Some(tom) = state.tom.as_ref() else {
        return text.split('\n').map(|line| RichLine::plain(Block::Text, line)).collect();
    };
    let mut at = 0;
    text.split('\n')
        .map(|line| {
            let read = read_line(tom, at, line);
            at += units(line) + 1;
            read
        })
        .collect()
}

/// Gives lines that start at unit `at` their kind and formatting. The first line's kind is left
/// alone unless `first_block`, for text put in partway along a line.
fn apply_lines(tom: &ITextDocument, at: i32, lines: &[RichLine], first_block: bool) {
    let mut start = at;
    for (index, line) in lines.iter().enumerate() {
        let length = units(&line.text);
        unsafe {
            if index > 0 || first_block {
                if let Ok(para) = tom.Range(start, start).and_then(|r| r.GetPara()) {
                    let _ = para.SetStyle(block_tag(line.block));
                }
            }
            if let Ok(font) = tom.Range(start, start + length).and_then(|r| r.GetFont()) {
                let _ = font.SetBold(tomFalse.0);
                let _ = font.SetItalic(tomFalse.0);
                let _ = font.SetStrikeThrough(tomFalse.0);
                let _ = font.SetName(&BSTR::from(gfx::ui_face()));
            }
            for span in &line.spans {
                let from = start + units_at(&line.text, span.start);
                let to = start + units_at(&line.text, span.end);
                if let Ok(font) = tom.Range(from, to).and_then(|r| r.GetFont()) {
                    set_flags(&font, span.style);
                }
            }
        }
        start += length + 1;
    }
}

fn set_flags(font: &ITextFont, style: RStyle) {
    let flag = |on: bool| if on { tomTrue.0 } else { tomFalse.0 };
    unsafe {
        let _ = font.SetBold(flag(style.bold));
        let _ = font.SetItalic(flag(style.italic));
        let _ = font.SetStrikeThrough(flag(style.strike));
        let _ = font.SetName(&BSTR::from(if style.code { gfx::mono_face() } else { gfx::ui_face() }));
    }
}

fn set_flag(font: &ITextFont, flag: Flag, on: bool) {
    let value = if on { tomTrue.0 } else { tomFalse.0 };
    unsafe {
        let _ = match flag {
            Flag::Bold => font.SetBold(value),
            Flag::Italic => font.SetItalic(value),
            Flag::Strike => font.SetStrikeThrough(value),
            Flag::Code => font.SetName(&BSTR::from(if on { gfx::mono_face() } else { gfx::ui_face() })),
        };
    }
}

/// Makes the paragraph at unit `start` a `block`, taking off what its old kind put on.
fn set_block(tom: &ITextDocument, start: i32, length: i32, new: Block) {
    let old = block_at(tom, start);
    unsafe {
        if let Ok(para) = tom.Range(start, start).and_then(|r| r.GetPara()) {
            let _ = para.SetStyle(block_tag(new));
        }
        if let Ok(font) = tom.Range(start, start + length + 1).and_then(|r| r.GetFont()) {
            if matches!(old, Block::Heading(_)) && !matches!(new, Block::Heading(_)) {
                let _ = font.SetBold(tomFalse.0);
            }
            if old == Block::Code && new != Block::Code {
                let _ = font.SetName(&BSTR::from(gfx::ui_face()));
            }
        }
    }
}

/// The selection's formatting, which with nothing selected is what's typed next.
fn selection_font(tom: &ITextDocument) -> windows::core::Result<ITextFont> {
    unsafe { tom.GetSelection().and_then(|s| s.GetFont()) }
}

/// Runs `change` as one step for undo.
fn as_one_step<R>(state: &Doc, change: impl FnOnce() -> R) -> R {
    let tom = state.tom.clone();
    if let Some(tom) = tom.as_ref() {
        unsafe {
            let _ = tom.BeginEditCollection();
        }
    }
    let result = change();
    if let Some(tom) = tom.as_ref() {
        unsafe {
            let _ = tom.EndEditCollection();
        }
    }
    result
}

/// Restyles soon, including lines `lines` even if their text hasn't changed.
fn restyle_lines(hwnd: HWND, lines: std::ops::Range<usize>) {
    let Some(state) = doc_state(hwnd) else { return };
    for index in lines {
        if let Some(entry) = state.styler.rich.get_mut(index) {
            entry.0.push('\u{0}');
        }
    }
    if !state.restyle_posted {
        state.restyle_posted = true;
        unsafe {
            let _ = PostMessageW(Some(hwnd), WM_DOC_RESTYLE, WPARAM(0), LPARAM(0));
        }
    }
}

/// The caret's line: its index, where it starts and ends in characters, and its text.
struct CaretLine {
    text: String,
    from: usize,
    to: usize,
    index: usize,
    start: usize,
    end: usize,
    line: String,
}

fn caret_line(state: &Doc) -> CaretLine {
    let (text, from, to) = selection(state);
    let chars: Vec<char> = text.chars().collect();
    let (start, end) = line_block(&chars, from, from);
    let index = chars[..start].iter().filter(|c| **c == '\n').count();
    let line = chars[start..end].iter().collect();
    CaretLine { text, from, to, index, start, end, line }
}

/// Puts whole lines `first..=last` back as `lines`, keeping their formatting, then selects
/// `select` in characters of the new text.
fn rewrite_lines(state: &Doc, first: usize, last: usize, lines: &[RichLine], select: (usize, usize)) {
    let Some(tom) = state.tom.clone() else { return };
    let text = read_text(state.edit);
    let old: Vec<&str> = text.split('\n').collect();
    let start: i32 = old[..first].iter().map(|l| units(l) + 1).sum();
    let end: i32 = start + old[first..=last.min(old.len() - 1)].iter().map(|l| units(l) + 1).sum::<i32>() - 1;
    let joined = lines.iter().map(|l| l.text.as_str()).collect::<Vec<_>>().join("\n");
    as_one_step(state, || {
        replace(state.edit, start, end, &joined);
        apply_lines(&tom, start, lines, true);
    });
    let updated = read_text(state.edit);
    set_sel(state.edit, units_at(&updated, select.0), units_at(&updated, select.1));
    unsafe {
        SendMessageW(state.edit, EM_SCROLLCARET, None, None);
    }
}

/// The lines the selection touches: the first and last index, and their start in characters.
fn chosen_lines(state: &Doc) -> (String, usize, usize, usize, usize, usize) {
    let (text, from, to) = selection(state);
    let chars: Vec<char> = text.chars().collect();
    let (start, end) = line_block(&chars, from, to);
    let first = chars[..start].iter().filter(|c| **c == '\n').count();
    let last = first + chars[start..end].iter().filter(|c| **c == '\n').count();
    (text, from, to, first, last, start)
}

/// After a character's been typed: turns the marks just finished into formatting.
fn after_typed(hwnd: HWND, typed: char) {
    let Some(state) = doc_state(hwnd) else { return };
    if !state.formatted || state.modal() || !matches!(typed, ' ' | '*' | '_' | '~' | '`') {
        return;
    }
    let Some(tom) = state.tom.clone() else { return };
    let caret = caret_line(state);
    if caret.from != caret.to {
        return;
    }
    let line_unit = units_at(&caret.text, caret.start);
    let rich = read_line(&tom, line_unit, &caret.line);
    if rich.block == Block::Code {
        return;
    }
    let at = caret.from - caret.start;
    let chars: Vec<char> = caret.line.chars().collect();
    let unit = |index: usize| line_unit + units_at(&caret.line, index);
    if typed == ' ' {
        let before: String = chars[..at].iter().collect();
        if let Some(start) = rt::typed_space(&before, rich.block) {
            as_one_step(state, || {
                replace(state.edit, unit(0), unit(start.remove), &start.insert);
                if start.block != rich.block {
                    set_block(&tom, line_unit, units(&caret.line) - units(&before) + units(&start.insert), start.block);
                }
            });
            restyle_lines(hwnd, caret.index..caret.index + 1);
        }
        return;
    }
    let code: Vec<bool> = rich.styles().iter().map(|s| s.code).collect();
    let Some(mark) = rt::typed_mark(&chars, &code, at) else { return };
    as_one_step(state, || unsafe {
        let (close_from, close_to) = (unit(mark.close.0), unit(mark.close.0 + mark.close.1));
        let (open_from, open_to) = (unit(mark.open.0), unit(mark.open.0 + mark.open.1));
        if let Ok(range) = tom.Range(close_from, close_to) {
            let _ = range.SetText(&BSTR::new());
        }
        if let Ok(range) = tom.Range(open_from, open_to) {
            let _ = range.SetText(&BSTR::new());
        }
        let end = close_from - (open_to - open_from);
        if let Ok(font) = tom.Range(open_from, end).and_then(|r| r.GetFont()) {
            set_flag(&font, mark.flag, true);
        }
        set_sel(state.edit, end, end);
        // What's typed next is plain again.
        if let Ok(font) = selection_font(&tom) {
            set_flag(&font, mark.flag, false);
        }
    });
    restyle_lines(hwnd, caret.index..caret.index + 1);
}

/// Enter, with formatting on: carries lists on, ends them, and leaves headings, quotes and code.
fn enter_formatted(hwnd: HWND) {
    let Some(state) = doc_state(hwnd) else { return };
    let Some(tom) = state.tom.clone() else { return };
    let caret = caret_line(state);
    let line_unit = units_at(&caret.text, caret.start);
    let block = block_at(&tom, line_unit);
    let blank = caret.line.trim().is_empty();
    let edit = state.edit;
    let line_break = |at: (usize, usize), then: usize| apply(edit, at, "\n", (then, then));
    match block {
        Block::Heading(_) => as_one_step(state, || {
            line_break((caret.from, caret.to), caret.from + 1);
            let text = read_text(edit);
            let lines: Vec<&str> = text.split('\n').collect();
            if caret.from == caret.start && !blank {
                // At a heading's start: the heading moves down, below an ordinary line.
                set_block(&tom, line_unit, 0, Block::Text);
            } else {
                let next = line_unit + units(lines.get(caret.index).copied().unwrap_or("")) + 1;
                set_block(&tom, next, units(lines.get(caret.index + 1).copied().unwrap_or("")), Block::Text);
                if let Ok(font) = selection_font(&tom) {
                    unsafe {
                        let _ = font.SetBold(tomFalse.0);
                    }
                }
            }
        }),
        Block::Quote | Block::Code if blank && caret.from == caret.to => {
            let next_is_code = caret.text.split('\n').nth(caret.index + 1).is_some_and(|_| block_at(&tom, line_unit + units(&caret.line) + 1) == Block::Code);
            if block == Block::Code && next_is_code {
                line_break((caret.from, caret.to), caret.from + 1);
            } else {
                as_one_step(state, || set_block(&tom, line_unit, units(&caret.line), Block::Text));
            }
        }
        Block::Quote | Block::Code => line_break((caret.from, caret.to), caret.from + 1),
        // ``` and Enter start a code block.
        Block::Text if caret.from == caret.to && caret.from == caret.end && caret.line.trim_start().starts_with("```") => as_one_step(state, || {
            apply(edit, (caret.start, caret.end), "", (caret.start, caret.start));
            set_block(&tom, line_unit, 0, Block::Code);
        }),
        Block::Text => {
            let before: String = caret.line.chars().take(caret.from - caret.start).collect();
            let after_blank = caret.line.chars().skip(caret.to.min(caret.end) - caret.start).all(char::is_whitespace);
            match rt::continue_line(&before) {
                rt::Continue::With(prefix) => {
                    let insert = format!("\n{prefix}");
                    let at = caret.from + insert.chars().count();
                    apply(edit, (caret.from, caret.to), &insert, (at, at));
                    // The new item starts plain, whatever the end of the last one was.
                    if let Ok(font) = selection_font(&tom) {
                        set_flags(&font, RStyle::default());
                    }
                }
                rt::Continue::EndList if after_blank => apply(edit, (caret.start, caret.end), "", (caret.start, caret.start)),
                _ => line_break((caret.from, caret.to), caret.from + 1),
            }
        }
    }
    restyle_lines(hwnd, caret.index..caret.index + 2);
}

/// Backspace at a line's start, with formatting on: a heading, quote or code line becomes an
/// ordinary one, and a list item loses its bullet. Returns false to leave it to the control.
fn backspace_formatted(hwnd: HWND) -> bool {
    let Some(state) = doc_state(hwnd) else { return false };
    let Some(tom) = state.tom.clone() else { return false };
    let caret = caret_line(state);
    if caret.from != caret.to {
        return false;
    }
    let line_unit = units_at(&caret.text, caret.start);
    let block = block_at(&tom, line_unit);
    if caret.from == caret.start && block != Block::Text {
        as_one_step(state, || set_block(&tom, line_unit, units(&caret.line), Block::Text));
        restyle_lines(hwnd, caret.index..caret.index + 1);
        return true;
    }
    if block == Block::Text {
        if let Some(item) = rt::item(&caret.line) {
            if caret.from == caret.start + item.content {
                apply(state.edit, (caret.start + item.indent, caret.start + item.content), "", (caret.start + item.indent, caret.start + item.indent));
                restyle_lines(hwnd, caret.index..caret.index + 1);
                return true;
            }
        }
    }
    false
}

/// Ctrl+B, Ctrl+I, Ctrl+E and Ctrl+Shift+X: formatting on or off for the selection, or for what's
/// typed next.
fn toggle_formatting(hwnd: HWND, flag: Flag) {
    let Some(state) = doc_state(hwnd) else { return };
    let Some(tom) = state.tom.clone() else { return };
    unsafe {
        let Ok(font) = selection_font(&tom) else { return };
        let on = match flag {
            Flag::Bold => font.GetBold().is_ok_and(|v| v == tomTrue.0),
            Flag::Italic => font.GetItalic().is_ok_and(|v| v == tomTrue.0),
            Flag::Strike => font.GetStrikeThrough().is_ok_and(|v| v == tomTrue.0),
            Flag::Code => is_mono(&font),
        };
        set_flag(&font, flag, !on);
    }
    let (_, _, _, first, last, _) = chosen_lines(state);
    restyle_lines(hwnd, first..last + 1);
}

/// Ctrl+1 to Ctrl+6: the chosen lines become headings of that level, or ordinary lines again.
fn toggle_heading(hwnd: HWND, level: u8) {
    let Some(state) = doc_state(hwnd) else { return };
    let Some(tom) = state.tom.clone() else { return };
    let (text, _, _, first, last, _) = chosen_lines(state);
    let lines: Vec<&str> = text.split('\n').collect();
    let starts: Vec<i32> = lines
        .iter()
        .scan(0, |at, line| {
            let start = *at;
            *at += units(line) + 1;
            Some(start)
        })
        .collect();
    let all_this = (first..=last).all(|i| block_at(&tom, starts[i]) == Block::Heading(level));
    let new = if all_this { Block::Text } else { Block::Heading(level) };
    as_one_step(state, || {
        for index in first..=last {
            set_block(&tom, starts[index], units(lines[index]), new);
        }
    });
    restyle_lines(hwnd, first..last + 1);
}

/// Ctrl+Enter, or a click on a box: ticks a task, unticks it, or makes the line one.
fn toggle_task_line(hwnd: HWND, index: usize) {
    let Some(state) = doc_state(hwnd) else { return };
    let text = read_text(state.edit);
    let Some(line) = text.split('\n').nth(index) else { return };
    let start: usize = text.split('\n').take(index).map(|l| l.chars().count() + 1).sum();
    let (from, to, insert) = rt::toggle_task(line);
    let (selection_from, selection_to) = get_sel(state.edit);
    let shift = insert.chars().count() as i64 - (to - from) as i64;
    let keep = |unit: i32| {
        let at = chars_at(&text, unit);
        if at >= start + to { (at as i64 + shift) as usize } else { at }
    };
    let select = (keep(selection_from), keep(selection_to));
    apply(state.edit, (start + from, start + to), &insert, select);
    restyle_lines(hwnd, index..index + 1);
}

/// Tab and Shift+Tab with formatting on: moves list items, or several lines, in and out.
fn indent_formatted(hwnd: HWND, outdent: bool) -> bool {
    let Some(state) = doc_state(hwnd) else { return false };
    let Some(tom) = state.tom.clone() else { return false };
    let (text, from, to, first, last, start) = chosen_lines(state);
    let texts: Vec<&str> = text.split('\n').collect();
    let several = last > first;
    if !several && rt::item(texts[first]).is_none() && !outdent {
        return false;
    }
    let mut at = texts[..first].iter().map(|l| units(l) + 1).sum::<i32>();
    let mut lines = Vec::new();
    let mut first_delta = 0i64;
    for (offset, line) in texts[first..=last].iter().enumerate() {
        let mut rich = read_line(&tom, at, line);
        at += units(line) + 1;
        let before = rich.text.chars().count() as i64;
        if outdent {
            let spaces = rich.text.chars().take(rt::INDENT.len()).take_while(|c| *c == ' ').count();
            rich.replace(0, spaces, "");
        } else if !rich.text.is_empty() {
            rich.replace(0, 0, rt::INDENT);
        }
        if offset == 0 {
            first_delta = rich.text.chars().count() as i64 - before;
        }
        lines.push(rich);
    }
    let changed = lines.iter().zip(&texts[first..=last]).any(|(rich, old)| rich.text != *old);
    if changed {
        let length: usize = lines.iter().map(|l| l.text.chars().count() + 1).sum::<usize>() - 1;
        let select = if from == to {
            let caret = (from as i64 + first_delta).max(start as i64) as usize;
            (caret, caret)
        } else {
            (start, start + length)
        };
        rewrite_lines(state, first, last, &lines, select);
        restyle_lines(hwnd, first..last + 1);
    }
    true
}

/// Alt+Up and Alt+Down with formatting on, keeping each line's formatting.
fn move_lines_formatted(hwnd: HWND, up: bool) {
    let Some(state) = doc_state(hwnd) else { return };
    let Some(tom) = state.tom.clone() else { return };
    let (text, from, to, first, last, _) = chosen_lines(state);
    let texts: Vec<&str> = text.split('\n').collect();
    if (up && first == 0) || (!up && last + 1 >= texts.len()) {
        return;
    }
    let (lo, hi) = if up { (first - 1, last) } else { (first, last + 1) };
    let mut at = texts[..lo].iter().map(|l| units(l) + 1).sum::<i32>();
    let mut lines: Vec<RichLine> = texts[lo..=hi]
        .iter()
        .map(|line| {
            let rich = read_line(&tom, at, line);
            at += units(line) + 1;
            rich
        })
        .collect();
    let shift;
    if up {
        let other = lines.remove(0);
        shift = -((other.text.chars().count() + 1) as i64);
        lines.push(other);
    } else {
        let other = lines.pop().unwrap_or_default();
        shift = (other.text.chars().count() + 1) as i64;
        lines.insert(0, other);
    }
    let moved = |at: usize| (at as i64 + shift) as usize;
    rewrite_lines(state, lo, hi, &lines, (moved(from), moved(to)));
    restyle_lines(hwnd, lo..hi + 1);
}

/// Ctrl+D with formatting on: the chosen lines again, below themselves.
fn duplicate_formatted(hwnd: HWND) {
    let Some(state) = doc_state(hwnd) else { return };
    let Some(tom) = state.tom.clone() else { return };
    let (text, from, to, first, last, _) = chosen_lines(state);
    let texts: Vec<&str> = text.split('\n').collect();
    let mut at = texts[..first].iter().map(|l| units(l) + 1).sum::<i32>();
    let block: Vec<RichLine> = texts[first..=last]
        .iter()
        .map(|line| {
            let rich = read_line(&tom, at, line);
            at += units(line) + 1;
            rich
        })
        .collect();
    let shift: usize = block.iter().map(|l| l.text.chars().count() + 1).sum();
    let lines: Vec<RichLine> = block.iter().chain(block.iter()).cloned().collect();
    rewrite_lines(state, first, last, &lines, (from + shift, to + shift));
    restyle_lines(hwnd, first..last + lines.len());
}

/// Paste with formatting on: Markdown pastes as what it shows.
fn paste_formatted(hwnd: HWND) {
    let Some(state) = doc_state(hwnd) else { return };
    let Some(tom) = state.tom.clone() else { return };
    let Some(clip) = crate::clipboard::read_text() else { return };
    let clip = clip.replace("\r\n", "\n").replace('\r', "\n");
    let lines = rt::from_markdown(&clip);
    let joined = lines.iter().map(|l| l.text.as_str()).collect::<Vec<_>>().join("\n");
    let caret = caret_line(state);
    let at = units_at(&caret.text, caret.from);
    let at_line_start = caret.from == caret.start;
    as_one_step(state, || {
        replace(state.edit, at, units_at(&caret.text, caret.to), &joined);
        apply_lines(&tom, at, &lines, at_line_start);
    });
    unsafe {
        SendMessageW(state.edit, EM_SCROLLCARET, None, None);
    }
    restyle_lines(hwnd, caret.index..caret.index + lines.len());
}

fn text_document(edit: HWND) -> Option<ITextDocument> {
    unsafe {
        let mut raw: *mut core::ffi::c_void = std::ptr::null_mut();
        let got = SendMessageW(edit, EM_GETOLEINTERFACE, None, Some(LPARAM(&mut raw as *mut _ as isize)));
        if got.0 == 0 || raw.is_null() {
            return None;
        }
        let ole = IRichEditOle::from_raw(raw);
        ole.cast::<ITextDocument>().ok()
    }
}

// --- Editing shortcuts --------------------------------------------------------------------

/// The text one level of indentation adds in this document.
fn indent_unit(state: &Doc) -> String {
    if state.is_note() || state.facts.language == Language::Markdown {
        md::INDENT.to_string()
    } else if state.spaces {
        " ".repeat(state.tab_size as usize)
    } else {
        "\t".to_string()
    }
}

/// Enter: carries a list, task list or quote on in Markdown, and the indentation in code. Always
/// a real line break, never RichEdit's soft one.
fn enter(state: &Doc) {
    let (text, from, to) = selection(state);
    let chars: Vec<char> = text.chars().collect();
    let line_start = chars[..from].iter().rposition(|c| *c == '\n').map_or(0, |i| i + 1);
    let line_end = chars[to..].iter().position(|c| *c == '\n').map_or(chars.len(), |i| to + i);
    let before: String = chars[line_start..from].iter().collect();
    let after_blank = chars[to..line_end].iter().all(|c| c.is_whitespace());
    let markdown = state.is_note() || state.facts.language == Language::Markdown;
    let continuation = if markdown && from > line_start { md::continue_line(&before) } else { md::Continue::Plain };
    match continuation {
        md::Continue::With(prefix) => {
            let insert = format!("\n{prefix}");
            let caret = from + insert.chars().count();
            apply(state.edit, (from, to), &insert, (caret, caret));
        }
        md::Continue::EndList if after_blank => apply(state.edit, (line_start, line_end), "", (line_start, line_start)),
        _ if !markdown && state.facts.language != Language::Plain || !markdown && before.starts_with([' ', '\t']) => {
            // Code keeps the line's indentation, and goes one further after an opening bracket.
            let mut indent: String = before.chars().take_while(|c| *c == ' ' || *c == '\t').collect();
            let trimmed = before.trim_end();
            if trimmed.ends_with(['{', '[', '(']) || (trimmed.ends_with(':') && matches!(state.facts.language, Language::Python | Language::Yaml)) {
                indent.push_str(&indent_unit(state));
            }
            let insert = format!("\n{indent}");
            let caret = from + insert.chars().count();
            apply(state.edit, (from, to), &insert, (caret, caret));
        }
        _ => apply(state.edit, (from, to), "\n", (from + 1, from + 1)),
    }
}

/// Tab and Shift+Tab. Several lines chosen, or a Markdown list item, move in and out as a block.
/// In a file, a lone Tab puts in the file's indentation. Returns false to let the control type it.
fn indent(state: &Doc, outdent: bool) -> bool {
    let (text, from, to) = selection(state);
    let chars: Vec<char> = text.chars().collect();
    let (start, end) = line_block(&chars, from, to);
    let block: String = chars[start..end].iter().collect();
    let several = block.contains('\n');
    let markdown = state.is_note() || state.facts.language == Language::Markdown;
    let in_list = markdown && md::list_item(&block).is_some();
    let unit = indent_unit(state);
    if !several && !in_list && !outdent {
        if markdown {
            return false;
        }
        // Spaces to the next tab stop.
        let column = chars[start..from].iter().map(|c| if *c == '\t' { state.tab_size as usize } else { 1 }).sum::<usize>();
        let insert = if unit == "\t" { "\t".to_string() } else { " ".repeat(state.tab_size as usize - column % state.tab_size.max(1) as usize) };
        let caret = from + insert.chars().count();
        apply(state.edit, (from, to), &insert, (caret, caret));
        return true;
    }
    let mut first_delta = 0i64;
    let mut changed = Vec::new();
    for (index, line) in block.split('\n').enumerate() {
        let new = if outdent {
            if let Some(rest) = line.strip_prefix('\t') {
                rest.to_string()
            } else {
                let width = unit.chars().count().max(1);
                let spaces = line.chars().take(width).take_while(|c| *c == ' ').count();
                line[spaces..].to_string()
            }
        } else if line.is_empty() {
            String::new()
        } else {
            format!("{unit}{line}")
        };
        if index == 0 {
            first_delta = new.chars().count() as i64 - line.chars().count() as i64;
        }
        changed.push(new);
    }
    let new_block = changed.join("\n");
    if new_block == block {
        return true;
    }
    let new_length = new_block.chars().count();
    let select = if from == to {
        let caret = (from as i64 + first_delta).max(start as i64) as usize;
        (caret, caret)
    } else {
        (start, start + new_length)
    };
    apply(state.edit, (start, end), &new_block, select);
    true
}

/// Rewrites the caret's line, keeping the caret the same distance from the line's end.
fn rewrite_line(state: &Doc, change: impl Fn(&str) -> String) {
    let (text, from, to) = selection(state);
    let chars: Vec<char> = text.chars().collect();
    let (start, end) = line_block(&chars, from, from);
    let line: String = chars[start..end].iter().collect();
    let new = change(&line);
    let from_end = end - from;
    let caret = (start + new.chars().count()).saturating_sub(from_end).max(start);
    let selection_length = to - from;
    apply(state.edit, (start, end), &new, (caret, caret + selection_length.min(new.chars().count())));
}

fn wrap(state: &Doc, marker: &str) {
    let (text, from, to) = selection(state);
    let chars: Vec<char> = text.chars().collect();
    let edit = md::toggle_wrap(&chars, from, to, marker);
    apply(state.edit, edit.range, &edit.text, edit.select);
}

fn link(state: &Doc) {
    let (text, from, to) = selection(state);
    let chars: Vec<char> = text.chars().collect();
    let edit = md::make_link(&chars, from, to);
    apply(state.edit, edit.range, &edit.text, edit.select);
}

/// Ctrl+/ comments the chosen lines out, or back in.
fn toggle_comment(state: &Doc) {
    let Some(lead) = state.facts.language.line_comment() else { return };
    let (text, from, to) = selection(state);
    let chars: Vec<char> = text.chars().collect();
    let (start, end) = line_block(&chars, from, to);
    let block: String = chars[start..end].iter().collect();
    let lead_trim = lead.trim_end();
    let all_commented = block.split('\n').filter(|l| !l.trim().is_empty()).all(|l| l.trim_start().starts_with(lead_trim));
    let indent = block.split('\n').filter(|l| !l.trim().is_empty()).map(|l| l.chars().take_while(|c| c.is_whitespace()).count()).min().unwrap_or(0);
    let lines: Vec<String> = block
        .split('\n')
        .map(|line| {
            if line.trim().is_empty() {
                return line.to_string();
            }
            if all_commented {
                let at = line.find(lead_trim).unwrap_or(0);
                let mut rest = &line[at + lead_trim.len()..];
                if lead.ends_with(' ') || rest.starts_with(' ') {
                    rest = rest.strip_prefix(' ').unwrap_or(rest);
                }
                format!("{}{rest}", &line[..at])
            } else {
                let split: usize = line.chars().take(indent).map(char::len_utf8).sum();
                let space = if lead.ends_with(' ') { "" } else { " " };
                format!("{}{lead}{space}{}", &line[..split], &line[split..])
            }
        })
        .collect();
    let new_block = lines.join("\n");
    let length = new_block.chars().count();
    apply(state.edit, (start, end), &new_block, if from == to { (start + length, start + length) } else { (start, start + length) });
}

/// Alt+Up and Alt+Down move the chosen lines past the line above or below.
fn move_lines(state: &Doc, up: bool) {
    let (text, from, to) = selection(state);
    let chars: Vec<char> = text.chars().collect();
    let (start, end) = line_block(&chars, from, to);
    let block: String = chars[start..end].iter().collect();
    if up {
        if start == 0 {
            return;
        }
        let above = chars[..start - 1].iter().rposition(|c| *c == '\n').map_or(0, |i| i + 1);
        let other: String = chars[above..start - 1].iter().collect();
        let shift = other.chars().count() + 1;
        apply(state.edit, (above, end), &format!("{block}\n{other}"), (from - shift, to - shift));
    } else {
        if end >= chars.len() {
            return;
        }
        let below = chars[end + 1..].iter().position(|c| *c == '\n').map_or(chars.len(), |i| end + 1 + i);
        let other: String = chars[end + 1..below].iter().collect();
        let shift = other.chars().count() + 1;
        apply(state.edit, (start, below), &format!("{other}\n{block}"), (from + shift, to + shift));
    }
}

/// Ctrl+D copies the chosen lines below themselves.
fn duplicate_lines(state: &Doc) {
    let (text, from, to) = selection(state);
    let chars: Vec<char> = text.chars().collect();
    let (start, end) = line_block(&chars, from, to);
    let block: String = chars[start..end].iter().collect();
    let shift = block.chars().count() + 1;
    apply(state.edit, (end, end), &format!("\n{block}"), (from + shift, to + shift));
}

/// Ctrl+Shift+K takes the chosen lines away.
fn delete_lines(state: &Doc) {
    let (text, from, to) = selection(state);
    let chars: Vec<char> = text.chars().collect();
    let (start, end) = line_block(&chars, from, to);
    let (a, b) = if end < chars.len() { (start, end + 1) } else { (start.saturating_sub(1), end) };
    let caret = a.min(chars.len() - (b - a));
    let caret = if end >= chars.len() && start > 0 { chars[..a].iter().rposition(|c| *c == '\n').map_or(0, |i| i + 1) } else { caret };
    apply(state.edit, (a, b), "", (caret, caret));
}

/// Paste as plain text, whatever else is on the clipboard.
fn paste(edit: HWND) {
    unsafe {
        SendMessageW(edit, EM_PASTESPECIAL, Some(WPARAM(windows::Win32::System::Ole::CF_UNICODETEXT.0 as usize)), Some(LPARAM(0)));
        SendMessageW(edit, EM_SCROLLCARET, None, None);
    }
}

/// Copy, and cut, as plain text.
fn copy(state: &Doc, cut: bool) {
    let (from, to) = get_sel(state.edit);
    if from == to {
        return;
    }
    let chosen = unsafe { state.tom.as_ref().and_then(|tom| tom.Range(from.min(to), from.max(to)).and_then(|r| r.GetText()).ok()).map(|t| t.to_string()) };
    let Some(chosen) = chosen else { return };
    crate::clipboard::write_text(&chosen.replace("\r\n", "\n").replace('\r', "\n").replace('\n', "\r\n"));
    if cut {
        replace(state.edit, from.min(to), from.max(to), "");
    }
}

fn set_zoom(state: &Doc, step: i32) {
    let percent = if step == 0 { 100 } else { (zoom(state.edit) / 10 * 10 + step * 10).clamp(50, 300) };
    unsafe {
        if percent == 100 {
            SendMessageW(state.edit, EM_SETZOOM, Some(WPARAM(0)), Some(LPARAM(0)));
        } else {
            SendMessageW(state.edit, EM_SETZOOM, Some(WPARAM(percent as usize)), Some(LPARAM(100)));
        }
    }
}

/// Opens the link under a Ctrl+click. Returns true if there was one.
fn open_link_at(state: &Doc, x: i32, y: i32) -> bool {
    let Some(tom) = state.tom.as_ref() else { return false };
    let point = POINTL { x, y };
    let unit = unsafe { SendMessageW(state.edit, EM_CHARFROMPOS, None, Some(LPARAM(&point as *const _ as isize))).0 as i32 };
    let (_, start) = paragraph_of(tom, unit);
    let line = unsafe {
        let Ok(range) = tom.Range(start, start) else { return false };
        let _ = range.Expand(tomParagraph.0);
        range.GetText().map(|t| t.to_string()).unwrap_or_default()
    };
    let line = line.trim_end_matches(['\r', '\n']);
    let index = chars_at(line, unit - start);
    let byte: usize = line.chars().take(index).map(char::len_utf8).sum();
    let Some(address) = md::link_at_position(line, byte) else { return false };
    let address = if address.starts_with("www.") { format!("https://{address}") } else { address };
    if !(address.starts_with("https://") || address.starts_with("http://") || address.starts_with("mailto:")) {
        return false;
    }
    let value = wide(&address);
    unsafe {
        ShellExecuteW(None, w!("open"), PCWSTR(value.as_ptr()), None, None, SW_SHOWNORMAL);
    }
    true
}

// --- Vim ----------------------------------------------------------------------------------

fn vim_key_for(vk: u16, ctrl: bool) -> Option<Key> {
    let key = match VIRTUAL_KEY(vk) {
        VK_ESCAPE => Key::Esc,
        VK_RETURN => Key::Enter,
        VK_BACK => Key::Backspace,
        VK_DELETE => Key::Delete,
        VK_TAB => Key::Tab,
        VK_LEFT => Key::Left,
        VK_RIGHT => Key::Right,
        VK_UP => Key::Up,
        VK_DOWN => Key::Down,
        VK_HOME => Key::Home,
        VK_END => Key::End,
        VK_PRIOR => Key::Ctrl('b'),
        VK_NEXT => Key::Ctrl('f'),
        VK_OEM_4 if ctrl => Key::Esc,
        _ if ctrl && (0x41..=0x5A).contains(&vk) => Key::Ctrl((vk as u8 + 32) as char),
        _ => return None,
    };
    Some(key)
}

/// Shows Vim's caret: a block on a character in Normal mode, the selection in Visual mode.
fn show_vim(hwnd: HWND) {
    let Some(state) = doc_state(hwnd) else { return };
    let Some(vim) = state.vim.as_ref() else { return };
    let text = read_text(state.edit);
    let length = text.chars().count();
    let (from, to) = match vim.mode() {
        Mode::Insert => {
            let (from, _) = get_sel(state.edit);
            (from, from)
        }
        Mode::Normal => {
            let chars: Vec<char> = text.chars().collect();
            let mut caret = state.caret.min(length);
            if caret == length && caret > 0 && chars[caret - 1] != '\n' {
                caret -= 1;
            } else if caret < length && chars[caret] == '\n' && caret > 0 && chars[caret - 1] != '\n' {
                caret -= 1;
            }
            state.caret = caret;
            let unit = units_at(&text, caret);
            if caret < length { (unit, unit + chars[caret].len_utf16() as i32) } else { (unit, unit) }
        }
        Mode::Visual | Mode::VisualLine => {
            let buffer = Buffer::new(&text, state.caret);
            let (a, b) = vim.selection(&buffer).unwrap_or((state.caret, state.caret));
            (units_at(&text, a), units_at(&text, b))
        }
    };
    if get_sel(state.edit) != (from, to) {
        set_sel(state.edit, from, to);
    }
    state.shown = (from, to);
    unsafe {
        SendMessageW(state.edit, EM_SCROLLCARET, None, None);
    }
}

/// Catches up with a selection that changed without Vim: a click, a drag, undo or select-all.
fn sync_vim(hwnd: HWND) {
    let Some(state) = doc_state(hwnd) else { return };
    let Some(vim) = state.vim.as_mut() else { return };
    let selection = get_sel(state.edit);
    if selection == state.shown || (vim.mode() == Mode::Insert && vim.prompt().is_none()) {
        return;
    }
    let text = read_text(state.edit);
    let (a, b) = (chars_at(&text, selection.0), chars_at(&text, selection.1));
    if b > a + 1 {
        vim.select(a);
        state.caret = b - 1;
    } else {
        vim.clicked();
        state.caret = a;
    }
    show_vim(hwnd);
}

/// Hands a key to Vim. Returns false when the control should handle it as ordinary typing.
fn vim_key(hwnd: HWND, key: Key) -> bool {
    sync_vim(hwnd);
    let Some(state) = doc_state(hwnd) else { return false };
    let edit = state.edit;
    let page_lines = state.page_lines();
    let text = read_text(edit);
    let insert = state.vim.as_ref().is_some_and(|vim| vim.mode() == Mode::Insert && vim.prompt().is_none());
    let caret = if insert { chars_at(&text, get_sel(edit).0) } else { state.caret };
    let mut buffer = Buffer::new(&text, caret);
    let clipboard = crate::clipboard::read_text;
    let env = Env { clipboard: &clipboard, page_lines };
    let Some(vim) = state.vim.as_mut() else { return false };
    let outcome = vim.key(&mut buffer, key, &env);
    if outcome.pass {
        refresh_status(hwnd);
        return false;
    }
    let old: Vec<char> = text.chars().collect();
    if old != buffer.text {
        let new = &buffer.text;
        let prefix = old.iter().zip(new.iter()).take_while(|(a, b)| a == b).count();
        let room = old.len().min(new.len()) - prefix;
        let suffix = old.iter().rev().zip(new.iter().rev()).take(room).take_while(|(a, b)| a == b).count();
        let inserted: String = new[prefix..new.len() - suffix].iter().collect();
        replace(edit, units_at(&text, prefix), units_at(&text, old.len() - suffix), &inserted);
    }
    let Some(state) = doc_state(hwnd) else { return true };
    state.caret = buffer.caret;
    let now_insert = state.vim.as_ref().is_some_and(|vim| vim.mode() == Mode::Insert);
    if now_insert {
        let current = read_text(edit);
        let unit = units_at(&current, buffer.caret);
        set_sel(edit, unit, unit);
    }
    for request in outcome.requests {
        carry_out(hwnd, request);
    }
    show_vim(hwnd);
    refresh_status(hwnd);
    true
}

fn carry_out(hwnd: HWND, request: Request) {
    let Some(state) = doc_state(hwnd) else { return };
    let edit = state.edit;
    let caret_from_control = |hwnd: HWND| {
        if let Some(state) = doc_state(hwnd) {
            let text = read_text(edit);
            state.caret = chars_at(&text, get_sel(edit).0);
            state.shown = (-1, -1);
        }
    };
    unsafe {
        match request {
            Request::Undo(times) | Request::Redo(times) => {
                let message = if matches!(request, Request::Undo(_)) { EM_UNDO } else { EM_REDO };
                for _ in 0..times.min(1000) {
                    if SendMessageW(edit, message, None, None).0 == 0 {
                        break;
                    }
                }
                caret_from_control(hwnd);
                restyle_soon(hwnd, true);
            }
            Request::Save => {
                let _ = PostMessageW(Some(state.main), WM_DOC_SAVE, WPARAM(hwnd.0 as usize), LPARAM(0));
            }
            Request::Close => {
                let _ = PostMessageW(Some(state.main), WM_DOC_CLOSE, WPARAM(hwnd.0 as usize), LPARAM(0));
            }
            Request::Copy(text) => {
                crate::clipboard::write_text(&text.replace('\n', "\r\n"));
            }
            Request::ScreenLines(lines) => {
                let text = read_text(edit);
                let unit = units_at(&text, state.caret);
                set_sel(edit, unit, unit);
                let original: WNDPROC = std::mem::transmute(state.original_edit_proc);
                let key = if lines > 0 { VK_DOWN } else { VK_UP };
                for _ in 0..lines.unsigned_abs().min(10_000) {
                    CallWindowProcW(original, edit, WM_KEYDOWN, WPARAM(key.0 as usize), LPARAM(0));
                }
                caret_from_control(hwnd);
            }
            Request::Scroll(lines) => {
                SendMessageW(edit, EM_LINESCROLL, Some(WPARAM(0)), Some(LPARAM(lines as isize)));
            }
            Request::ScrollCaret(place) => {
                let text = read_text(edit);
                let unit = units_at(&text, state.caret);
                let line = SendMessageW(edit, EM_EXLINEFROMCHAR, None, Some(LPARAM(unit as isize))).0 as i32;
                let first = SendMessageW(edit, EM_GETFIRSTVISIBLELINE, None, None).0 as i32;
                let page = state.page_lines() as i32;
                let target = match place {
                    Place::Top => line,
                    Place::Middle => line - page / 2,
                    Place::Bottom => line - page + 1,
                };
                SendMessageW(edit, EM_LINESCROLL, Some(WPARAM(0)), Some(LPARAM((target.max(0) - first) as isize)));
            }
        }
    }
}

/// Whether Vim takes this Ctrl key here, before Slate's own shortcuts get it.
pub fn vim_wants(hwnd: HWND, vk: u16) -> bool {
    let Some(state) = doc_state(hwnd) else { return false };
    let Some(vim) = state.vim.as_ref() else { return false };
    let insert = vim.mode() == Mode::Insert && vim.prompt().is_none();
    if insert {
        // Ctrl+W and Ctrl+U delete in Insert mode, as in Vim.
        matches!(vk, 0x57 | 0x55)
    } else {
        // Normal mode's Ctrl keys: paging, jumps, increments and window commands.
        matches!(vk, 0x57 | 0x46 | 0x42 | 0x44 | 0x55 | 0x45 | 0x59 | 0x4F | 0x49 | 0x52 | 0x41 | 0x58 | 0x56 | 0x48 | 0x47)
    }
}

// --- Keys ---------------------------------------------------------------------------------

/// What a key does before the control sees it. `None` leaves it to the control.
fn key_down(hwnd: HWND, vk: u16, system: bool) -> Option<LRESULT> {
    let state = doc_state(hwnd)?;
    let alt = key_held(VK_MENU);
    // AltGr is Ctrl+Alt: its characters are typing, not shortcuts.
    let ctrl = key_held(VK_CONTROL) && !alt;
    let shift = key_held(VK_SHIFT);
    let key = VIRTUAL_KEY(vk);
    let handled = Some(LRESULT(0));
    state.notice = None;
    if system {
        if alt && !key_held(VK_CONTROL) && (key == VK_UP || key == VK_DOWN) && !state.modal() {
            if state.formatted {
                move_lines_formatted(hwnd, key == VK_UP);
            } else {
                move_lines(state, key == VK_UP);
            }
            return handled;
        }
        return None;
    }
    if ctrl && (key == VK_OEM_PLUS || key == VK_ADD) {
        set_zoom(state, 1);
        refresh_status(hwnd);
        return handled;
    }
    if ctrl && (key == VK_OEM_MINUS || key == VK_SUBTRACT) {
        set_zoom(state, -1);
        refresh_status(hwnd);
        return handled;
    }
    if ctrl && (vk == 0x30 || key == VK_NUMPAD0) {
        set_zoom(state, 0);
        refresh_status(hwnd);
        return handled;
    }
    if state.vim.is_some() {
        if state.modal() {
            let prompt = state.vim.as_ref().is_some_and(|vim| vim.prompt().is_some());
            // Copy and undo keep working as anywhere else.
            if ctrl && !prompt && matches!(vk, 0x43 | 0x5A) {
                match vk {
                    0x43 => copy(state, false),
                    _ => unsafe {
                        let original: WNDPROC = std::mem::transmute(state.original_edit_proc);
                        CallWindowProcW(original, state.edit, WM_KEYDOWN, WPARAM(vk as usize), LPARAM(0));
                    },
                }
                if vk == 0x5A {
                    restyle_soon(hwnd, true);
                }
                sync_vim(hwnd);
                refresh_status(hwnd);
                return handled;
            }
            if let Some(vim_key_value) = vim_key_for(vk, ctrl) {
                vim_key(hwnd, vim_key_value);
            }
            // Characters come as WM_CHAR. Nothing else goes to the control.
            return handled;
        }
        // Insert mode.
        match vim_key_for(vk, ctrl) {
            Some(Key::Esc) | Some(Key::Ctrl('w')) | Some(Key::Ctrl('u')) => {
                vim_key(hwnd, vim_key_for(vk, ctrl).unwrap_or(Key::Esc));
                return handled;
            }
            Some(k @ (Key::Enter | Key::Backspace | Key::Delete | Key::Tab | Key::Left | Key::Right | Key::Up | Key::Down | Key::Home | Key::End)) if !ctrl => {
                // Typed by the control or below, and remembered for `.` and macros.
                vim_key(hwnd, k);
            }
            _ => {}
        }
    }
    let state = doc_state(hwnd)?;
    let markdown = state.is_note() || state.facts.language == Language::Markdown;
    if ctrl && state.formatted {
        match vk {
            0x42 => toggle_formatting(hwnd, Flag::Bold),
            0x49 => toggle_formatting(hwnd, Flag::Italic),
            0x45 => toggle_formatting(hwnd, Flag::Code),
            0x58 if shift => toggle_formatting(hwnd, Flag::Strike),
            0x4B if shift => delete_lines(state),
            0x44 => duplicate_formatted(hwnd),
            0x31..=0x36 => toggle_heading(hwnd, (vk - 0x30) as u8),
            0x43 => copy(state, false),
            0x58 => copy(state, true),
            0x56 => paste_formatted(hwnd),
            _ if key == VK_RETURN => toggle_task_line(hwnd, caret_line(state).index),
            _ if key == VK_INSERT => copy(state, false),
            // Undo and redo can bring back a line's kind without changing its text.
            0x5A | 0x59 => {
                restyle_soon(hwnd, true);
                return None;
            }
            0x41 => return None,
            _ if matches!(key, VK_LEFT | VK_RIGHT | VK_UP | VK_DOWN | VK_HOME | VK_END | VK_BACK | VK_DELETE | VK_PRIOR | VK_NEXT) => return None,
            _ => {}
        }
        refresh_status(hwnd);
        return handled;
    }
    if ctrl {
        match vk {
            0x42 if markdown => wrap(state, "**"),
            0x49 if markdown => wrap(state, "*"),
            0x45 if markdown => wrap(state, "`"),
            0x58 if shift && markdown => wrap(state, "~~"),
            0x4B if shift => delete_lines(state),
            0x4B if markdown => link(state),
            0x44 => duplicate_lines(state),
            0x31..=0x36 if markdown => {
                let level = (vk - 0x30) as u8;
                rewrite_line(state, |line| md::toggle_heading(line, level));
            }
            0xBF => toggle_comment(state),
            0x43 => copy(state, false),
            0x58 => copy(state, true),
            0x56 => paste(state.edit),
            _ if key == VK_RETURN && markdown => rewrite_line(state, md::toggle_task),
            _ if key == VK_INSERT => copy(state, false),
            // Undo, redo, select all, and moving by words keep their usual meaning.
            0x5A | 0x59 | 0x41 => return None,
            _ if matches!(key, VK_LEFT | VK_RIGHT | VK_UP | VK_DOWN | VK_HOME | VK_END | VK_BACK | VK_DELETE | VK_PRIOR | VK_NEXT) => return None,
            // RichEdit's own shortcuts would change fonts and alignment, which text doesn't have.
            _ => {}
        }
        refresh_status(hwnd);
        return handled;
    }
    if shift && key == VK_INSERT {
        if state.formatted {
            paste_formatted(hwnd);
        } else {
            paste(state.edit);
        }
        return handled;
    }
    if shift && key == VK_DELETE {
        copy(state, true);
        return handled;
    }
    if key == VK_RETURN {
        if state.formatted {
            enter_formatted(hwnd);
        } else {
            enter(state);
        }
        return handled;
    }
    let indented = if state.formatted { key == VK_TAB && indent_formatted(hwnd, shift) } else { key == VK_TAB && indent(state, shift) };
    // Backspace at a line's start takes off its heading, quote or bullet before anything else.
    let unformatted = !shift && key == VK_BACK && state_after(hwnd).formatted && backspace_formatted(hwnd);
    if indented || unformatted {
        // Both keys type a character too, which mustn't follow.
        state_after(hwnd).swallow_char = true;
        return handled;
    }
    None
}

/// Ticks or unticks the task whose box is under a click. Returns true if there was one.
fn click_task(hwnd: HWND, x: i32, y: i32) -> bool {
    let Some(state) = doc_state(hwnd) else { return false };
    let point = POINTL { x, y };
    let unit = unsafe { SendMessageW(state.edit, EM_CHARFROMPOS, None, Some(LPARAM(&point as *const _ as isize))).0 as i32 };
    let text = read_text(state.edit);
    let index = chars_at(&text, unit);
    let chars: Vec<char> = text.chars().collect();
    let (start, end) = line_block(&chars, index, index);
    let line: String = chars[start..end].iter().collect();
    let Some(item) = rt::item(&line) else { return false };
    if !matches!(item.kind, rt::ItemKind::Task { .. }) || index != start + item.indent {
        return false;
    }
    // The point has to be on the box itself, not just nearest to it.
    let place = |at: usize| {
        let mut point = POINTL::default();
        unsafe {
            SendMessageW(state.edit, EM_POSFROMCHAR, Some(WPARAM(&mut point as *mut _ as usize)), Some(LPARAM(units_at(&text, at) as isize)));
        }
        point
    };
    let (left, right) = (place(index).x, place(index + 1).x);
    if x < left || x >= right.max(left + 1) {
        return false;
    }
    let line_index = chars[..start].iter().filter(|c| **c == '\n').count();
    toggle_task_line(hwnd, line_index);
    true
}

/// Restyles once the current message is done. `all` restyles every line.
fn restyle_soon(hwnd: HWND, all: bool) {
    if let Some(state) = doc_state(hwnd) {
        if all {
            state.styler.rich.clear();
        }
        state.restyle_posted = true;
    }
    unsafe {
        let _ = PostMessageW(Some(hwnd), WM_DOC_RESTYLE, WPARAM(all as usize), LPARAM(0));
    }
}

/// The state again, after something that may have changed it from inside a message.
fn state_after(hwnd: HWND) -> &'static mut Doc {
    doc_state(hwnd).expect("document state")
}

fn char_typed(hwnd: HWND, ch: u32) -> Option<LRESULT> {
    let state = doc_state(hwnd)?;
    if std::mem::take(&mut state.swallow_char) {
        return Some(LRESULT(0));
    }
    let ctrl = key_held(VK_CONTROL) && !key_held(VK_MENU);
    if state.modal() {
        if ch >= 0x20 && ch != 0x7F {
            if let Some(c) = char::from_u32(ch) {
                vim_key(hwnd, Key::Char(c));
            }
        }
        return Some(LRESULT(0));
    }
    // Control characters never become text: Enter is a key above, and Ctrl's are shortcuts.
    if matches!(ch, 0x0A | 0x0B | 0x0D | 0x1B | 0x7F) || (ctrl && ch < 0x20) {
        return Some(LRESULT(0));
    }
    if state.vim.is_some() && ch >= 0x20 {
        if let Some(c) = char::from_u32(ch) {
            vim_key(hwnd, Key::Char(c));
        }
    }
    None
}

unsafe extern "system" fn edit_proc(edit: HWND, message: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    unsafe {
        let parent = GetParent(edit).unwrap_or_default();
        let Some(state) = doc_state(parent) else {
            return DefWindowProcW(edit, message, wparam, lparam);
        };
        let original: WNDPROC = std::mem::transmute(state.original_edit_proc);
        match message {
            WM_RBUTTONUP => {
                text_menu(parent, crate::util::loword(lparam.0), crate::util::hiword(lparam.0));
                return LRESULT(0);
            }
            // The menu key, or Shift+F10: the menu opens at the caret.
            WM_CONTEXTMENU => {
                let mut caret = POINT::default();
                let _ = GetCaretPos(&mut caret);
                text_menu(parent, caret.x, caret.y + scale(18, dpi(parent)));
                return LRESULT(0);
            }
            WM_KEYDOWN | WM_SYSKEYDOWN => {
                stop_glide(parent);
                if let Some(result) = key_down(parent, wparam.0 as u16, message == WM_SYSKEYDOWN) {
                    refresh_gutter(parent);
                    return result;
                }
                let result = CallWindowProcW(original, edit, message, wparam, lparam);
                refresh_gutter(parent);
                style_visible(parent);
                return result;
            }
            WM_CHAR => {
                if let Some(result) = char_typed(parent, wparam.0 as u32) {
                    return result;
                }
                // Backspace too: joining two lines changes how many there are, which is checked.
                state.typing = wparam.0 >= 0x20 || wparam.0 == 0x08;
                let result = CallWindowProcW(original, edit, message, wparam, lparam);
                if let Some(state) = doc_state(parent) {
                    state.typing = false;
                }
                if let Some(typed) = char::from_u32(wparam.0 as u32) {
                    after_typed(parent, typed);
                }
                return result;
            }
            WM_PASTE => {
                if state.formatted {
                    paste_formatted(parent);
                } else {
                    paste(edit);
                }
                return LRESULT(0);
            }
            WM_COPY | WM_CUT => {
                copy(state, message == WM_CUT);
                return LRESULT(0);
            }
            WM_LBUTTONDOWN if wparam.0 & 0x0008 != 0 => {
                if open_link_at(state, crate::util::loword(lparam.0), crate::util::hiword(lparam.0)) {
                    return LRESULT(0);
                }
            }
            // A click on a task's box ticks it, without moving the caret.
            WM_LBUTTONDOWN if state.formatted && !state.modal() && click_task(parent, crate::util::loword(lparam.0), crate::util::hiword(lparam.0)) => {
                return LRESULT(0);
            }
            WM_LBUTTONUP | WM_LBUTTONDBLCLK => {
                let result = CallWindowProcW(original, edit, message, wparam, lparam);
                sync_vim(parent);
                refresh_status(parent);
                return result;
            }
            // RichEdit lays a big file out in the background on its own timer, up to a tenth of a
            // second a tick. That waits while the view glides, and carries on once it settles.
            WM_TIMER if state.glide.is_some() => {
                return LRESULT(0);
            }
            // Ctrl+wheel zooms, and Shift+wheel scrolls sideways: both stay the control's own.
            WM_MOUSEWHEEL if wparam.0 & 0x000C == 0 && glide_wheel(parent, (wparam.0 >> 16) as u16 as i16) => {
                return LRESULT(0);
            }
            WM_MOUSEWHEEL | WM_VSCROLL => {
                if message == WM_VSCROLL {
                    stop_glide(parent);
                }
                let result = CallWindowProcW(original, edit, message, wparam, lparam);
                if message == WM_MOUSEWHEEL && wparam.0 & 0x0008 != 0 {
                    refresh_status(parent);
                }
                refresh_gutter(parent);
                style_visible(parent);
                return result;
            }
            WM_SETFOCUS => {
                let _ = PostMessageW(Some(state.main), WM_DOC_STATE, WPARAM(parent.0 as usize), LPARAM(1));
            }
            _ => {}
        }
        CallWindowProcW(original, edit, message, wparam, lparam)
    }
}

// --- Smooth scrolling ---------------------------------------------------------------------

/// A wheel scroll in motion: where the view is, in pixels from the top, and where it's headed.
/// More turns of the wheel move the target, so fast spinning builds up speed.
struct Glide {
    pos: f64,
    target: f64,
    x: i32,
    last: Instant,
}

/// How quickly a glide closes in: about two-thirds of the remaining way every 55 ms. Each frame
/// moves by how long it's really been, so the speed is the same at 60 Hz or 300 Hz.
const GLIDE_MS: f64 = 55.0;

fn scroll_pos(edit: HWND) -> POINT {
    let mut point = POINT::default();
    unsafe {
        SendMessageW(edit, EM_GETSCROLLPOS, None, Some(LPARAM(&mut point as *mut _ as isize)));
    }
    point
}

/// Whether Windows' "Animation effects" are on. Off, the wheel jumps as it always did.
fn animations_on() -> bool {
    let mut on = windows::core::BOOL(1);
    unsafe {
        let _ = SystemParametersInfoW(SPI_GETCLIENTAREAANIMATION, 0, Some(&mut on as *mut _ as *mut _), SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0));
    }
    on.as_bool()
}

/// Starts or extends a glide for a turn of the wheel. Returns false when the control should
/// scroll the usual way.
fn glide_wheel(hwnd: HWND, wheel: i16) -> bool {
    let Some(state) = doc_state(hwnd) else { return false };
    if !state.settings.smooth_scrolling || !animations_on() {
        return false;
    }
    let mut lines = 3u32;
    unsafe {
        let _ = SystemParametersInfoW(SPI_GETWHEELSCROLLLINES, 0, Some(&mut lines as *mut _ as *mut _), SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0));
    }
    let mut client = RECT::default();
    unsafe {
        let _ = GetClientRect(state.edit, &mut client);
    }
    let page = (client.bottom - client.top).max(1) as f64;
    let line = state.text_size() as f64 * if state.prose { 1.6 } else { 1.35 } * zoom(state.edit) as f64 / 100.0 * dpi(hwnd) as f64 / 96.0;
    // "One screen at a time" in Windows' mouse settings comes through as u32::MAX.
    let notch = if lines == u32::MAX { page * 0.9 } else { (lines.max(1) as f64 * line).min(page * 0.9) };
    let delta = wheel as f64 / 120.0 * notch;
    let glide = state.glide.get_or_insert_with(|| {
        let at = scroll_pos(state.edit);
        // Moves on the screen's next refresh.
        frames::start(hwnd);
        Glide { pos: at.y as f64, target: at.y as f64, x: at.x, last: Instant::now() }
    });
    glide.target = (glide.target - delta).max(0.0);
    true
}

/// Moves a glide one frame along, and ends it on arriving or reaching the top or bottom.
fn glide_step(hwnd: HWND) {
    let Some(state) = doc_state(hwnd) else { return };
    let Some(glide) = state.glide.as_mut() else {
        frames::stop(hwnd);
        return;
    };
    let now = Instant::now();
    let elapsed = now.duration_since(glide.last).as_secs_f64() * 1000.0;
    glide.last = now;
    let share = 1.0 - (-elapsed / GLIDE_MS).exp();
    let left = glide.target - glide.pos;
    // Never slower than 0.2 px a millisecond, so the last few pixels arrive briskly rather
    // than creeping in one at a time.
    let step = (left.abs() * share).max(0.2 * elapsed).min(left.abs());
    glide.pos += step.copysign(left);
    let arrived = (glide.target - glide.pos).abs() < 0.5;
    if arrived {
        glide.pos = glide.target;
    }
    let want = glide.pos.round() as i32;
    let mut point = POINT { x: glide.x, y: want };
    GLIDING.with(|cell| cell.set(true));
    unsafe {
        SendMessageW(state.edit, EM_SETSCROLLPOS, None, Some(LPARAM(&mut point as *mut _ as isize)));
    }
    GLIDING.with(|cell| cell.set(false));
    // The control stops at the end of the text: so does the glide.
    let reached = (scroll_pos(state.edit).y - want).abs() > 1;
    if arrived || reached {
        stop_glide(hwnd);
    }
    refresh_gutter(hwnd);
    style_visible(hwnd);
    unsafe {
        // Painted now, inside this refresh, rather than whenever Windows gets round to it.
        let _ = UpdateWindow(state.edit);
        let _ = UpdateWindow(hwnd);
    }
}

thread_local! {
    /// Set while a glide moves the view, whose own WM_VSCROLL mustn't end the glide.
    static GLIDING: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

thread_local! {
    /// Set while the text is scrolled to match its preview, which the preview needn't hear back.
    static FOLLOWING: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Tells the main window the text has scrolled, so a preview of it can follow.
fn note_scroll(hwnd: HWND) {
    let Some(state) = doc_state(hwnd) else { return };
    let y = scroll_pos(state.edit).y;
    if y == state.seen_scroll {
        return;
    }
    state.seen_scroll = y;
    if !FOLLOWING.with(|cell| cell.get()) {
        unsafe {
            let _ = PostMessageW(Some(state.main), WM_DOC_STATE, WPARAM(hwnd.0 as usize), LPARAM(2));
        }
    }
}

/// How far down the view a unit of the text is drawn, in the control's own coordinates.
fn y_of(edit: HWND, unit: i32) -> i32 {
    let mut point = POINTL::default();
    unsafe {
        SendMessageW(edit, EM_POSFROMCHAR, Some(WPARAM(&mut point as *mut _ as usize)), Some(LPARAM(unit as isize)));
    }
    point.y
}

/// The top of the area the text is drawn in.
fn text_top(edit: HWND) -> i32 {
    let mut area = RECT::default();
    unsafe {
        SendMessageW(edit, EM_GETRECT, None, Some(LPARAM(&mut area as *mut _ as isize)));
    }
    area.top
}

/// The furthest the text scrolls, in the units of its scroll bar.
fn scroll_range(edit: HWND) -> (i32, i32) {
    let mut info = SCROLLINFO { cbSize: size_of::<SCROLLINFO>() as u32, fMask: SIF_RANGE | SIF_PAGE | SIF_POS, ..Default::default() };
    unsafe {
        let _ = GetScrollInfo(edit, SB_VERT, &mut info);
    }
    (info.nPos, (info.nMax - info.nMin + 1 - info.nPage as i32).max(0))
}

/// Where the text is scrolled to: the line at the top of the view, counted from 0, with how
/// much of it has gone past as its fraction; and how far through the whole text that is, from
/// 0 to 1.
pub fn scroll_place(hwnd: HWND) -> (f64, f64) {
    let Some(state) = doc_state(hwnd) else { return (0.0, 0.0) };
    let (at, most) = scroll_range(state.edit);
    let through = if most > 0 { (at as f64 / most as f64).clamp(0.0, 1.0) } else { 0.0 };
    let Some(tom) = state.tom.as_ref() else { return (0.0, through) };
    unsafe {
        let first = SendMessageW(state.edit, EM_GETFIRSTVISIBLELINE, None, None).0;
        let unit = SendMessageW(state.edit, EM_LINEINDEX, Some(WPARAM(first as usize)), None).0 as i32;
        let (line, start) = paragraph_of(tom, unit.max(0));
        // A wrapped line takes several rows: how far down it the top of the view has got.
        let mut part = 0.0;
        if let Ok(range) = tom.Range(start, start) {
            if range.Move(tomParagraph.0, 1).unwrap_or(0) > 0 {
                let (from, to) = (y_of(state.edit, start), y_of(state.edit, range.GetStart().unwrap_or(start)));
                if to > from {
                    part = ((text_top(state.edit) - from) as f64 / (to - from) as f64).clamp(0.0, 0.999);
                }
            }
        }
        (line as f64 + part, through)
    }
}

/// Scrolls the text to where its preview is: to a line, counted from 0 with a fraction for part
/// of the way down it, or with no line to go by, to a fraction of the whole text.
pub fn scroll_to(hwnd: HWND, line: Option<f64>, through: f64) {
    let Some(state) = doc_state(hwnd) else { return };
    let mut point = scroll_pos(state.edit);
    match line {
        Some(line) => {
            let Some(tom) = state.tom.as_ref() else { return };
            let whole = line.max(0.0).floor();
            unsafe {
                let Ok(range) = tom.Range(0, 0) else { return };
                let _ = range.Move(tomParagraph.0, whole.min(i32::MAX as f64) as i32);
                let from = y_of(state.edit, range.GetStart().unwrap_or(0));
                let to = if range.Move(tomParagraph.0, 1).unwrap_or(0) > 0 { y_of(state.edit, range.GetStart().unwrap_or(0)) } else { from };
                let want = from as f64 + (line - whole).clamp(0.0, 1.0) * (to - from).max(0) as f64;
                point.y = (point.y as f64 + want - text_top(state.edit) as f64).round().max(0.0) as i32;
            }
        }
        None => {
            let (at, most) = scroll_range(state.edit);
            // The scroll bar counts in pixels, as the scroll position does.
            point.y += (through.clamp(0.0, 1.0) * most as f64).round() as i32 - at;
            point.y = point.y.max(0);
        }
    }
    stop_glide(hwnd);
    FOLLOWING.with(|cell| cell.set(true));
    unsafe {
        SendMessageW(state.edit, EM_SETSCROLLPOS, None, Some(LPARAM(&mut point as *mut _ as isize)));
    }
    refresh_gutter(hwnd);
    FOLLOWING.with(|cell| cell.set(false));
    style_visible(hwnd);
}

/// Ends a glide where it is, for a key, a click or the scroll bar taking over.
fn stop_glide(hwnd: HWND) {
    if GLIDING.with(|cell| cell.get()) {
        return;
    }
    if doc_state(hwnd).is_some_and(|state| state.glide.take().is_some()) {
        frames::stop(hwnd);
    }
}

/// The screen's refresh, as a message to each document that's gliding. A thread waits on the
/// desktop compositor (`DwmFlush` returns once per refresh, at whatever rate the monitor runs)
/// and posts a frame to every document that asked, never queueing a second before the first is
/// taken. Windows' timers can't do this: they tick at most 64 times a second.
mod frames {
    use super::WM_DOC_FRAME;
    use std::collections::HashMap;
    use std::sync::{Condvar, Mutex, OnceLock};
    use std::time::{Duration, Instant};
    use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
    use windows::Win32::Graphics::Dwm::DwmFlush;
    use windows::Win32::UI::WindowsAndMessaging::PostMessageW;

    struct Pump {
        /// Documents wanting frames, and whether one is already on its way to each.
        docs: Mutex<HashMap<isize, bool>>,
        wake: Condvar,
    }

    fn pump() -> &'static Pump {
        static PUMP: OnceLock<Pump> = OnceLock::new();
        let mut fresh = false;
        let pump = PUMP.get_or_init(|| {
            fresh = true;
            Pump { docs: Mutex::new(HashMap::new()), wake: Condvar::new() }
        });
        if fresh {
            let _ = std::thread::Builder::new().name("frames".into()).spawn(move || run(pump));
        }
        pump
    }

    fn run(pump: &'static Pump) {
        loop {
            {
                let mut docs = pump.docs.lock().unwrap_or_else(|e| e.into_inner());
                while docs.is_empty() {
                    docs = pump.wake.wait(docs).unwrap_or_else(|e| e.into_inner());
                }
            }
            let before = Instant::now();
            // Without the compositor (or if it answers at once), wait about a 240 Hz frame.
            if unsafe { DwmFlush() }.is_err() || before.elapsed() < Duration::from_micros(500) {
                std::thread::sleep(Duration::from_millis(4));
            }
            let mut docs = pump.docs.lock().unwrap_or_else(|e| e.into_inner());
            for (&hwnd, sent) in docs.iter_mut() {
                if !*sent {
                    *sent = true;
                    unsafe {
                        let _ = PostMessageW(Some(HWND(hwnd as *mut _)), WM_DOC_FRAME, WPARAM(0), LPARAM(0));
                    }
                }
            }
        }
    }

    pub fn start(hwnd: HWND) {
        let pump = pump();
        pump.docs.lock().unwrap_or_else(|e| e.into_inner()).insert(hwnd.0 as isize, false);
        pump.wake.notify_one();
    }

    pub fn stop(hwnd: HWND) {
        pump().docs.lock().unwrap_or_else(|e| e.into_inner()).remove(&(hwnd.0 as isize));
    }

    /// A frame arrived, so the next may be sent.
    pub fn taken(hwnd: HWND) {
        if let Some(sent) = pump().docs.lock().unwrap_or_else(|e| e.into_inner()).get_mut(&(hwnd.0 as isize)) {
            *sent = false;
        }
    }
}

// --- The window ---------------------------------------------------------------------------

fn dpi(hwnd: HWND) -> u32 {
    unsafe { GetDpiForWindow(hwnd) }
}

fn status_height(hwnd: HWND) -> i32 {
    let Some(state) = doc_state(hwnd) else { return 0 };
    if state.settings_hide_status() { 0 } else { scale(STATUS_DIP, dpi(hwnd)) }
}

impl Doc {
    fn settings_hide_status(&self) -> bool {
        HIDE_STATUS.with(|cell| cell.get())
    }
}

thread_local! {
    /// Distraction-free mode hides the status bar of every document.
    static HIDE_STATUS: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

pub fn set_status_hidden(hidden: bool) {
    HIDE_STATUS.with(|cell| cell.set(hidden));
}

fn status_rect(hwnd: HWND) -> RECT {
    let mut rect = RECT::default();
    unsafe {
        let _ = GetClientRect(hwnd, &mut rect);
    }
    RECT { top: rect.bottom - status_height(hwnd), ..rect }
}

fn refresh_status(hwnd: HWND) {
    let rect = status_rect(hwnd);
    unsafe {
        let _ = InvalidateRect(Some(hwnd), Some(&rect), false);
    }
}

fn gutter_width(hwnd: HWND) -> i32 {
    let Some(state) = doc_state(hwnd) else { return 0 };
    if state.prose || !state.settings.line_numbers {
        return 0;
    }
    let digits = state.lines.max(1).to_string().len().max(3) as i32;
    let char_width = (state.settings.code_text_size as f32 * 0.62) as i32;
    scale(char_width * digits + 28, dpi(hwnd))
}

fn refresh_gutter(hwnd: HWND) {
    // Everything that scrolls the text comes through here.
    note_scroll(hwnd);
    let width = gutter_width(hwnd);
    if width == 0 {
        return;
    }
    let mut rect = RECT::default();
    unsafe {
        let _ = GetClientRect(hwnd, &mut rect);
        rect.right = width;
        rect.bottom -= status_height(hwnd);
        let _ = InvalidateRect(Some(hwnd), Some(&rect), false);
    }
}

/// Line and column of the caret, counted from 1.
fn caret_place(state: &Doc) -> (usize, usize) {
    let unit = match state.vim.as_ref() {
        Some(vim) if vim.mode() != Mode::Insert => units_at(&state.text, state.caret),
        _ => get_sel(state.edit).0,
    };
    let Some(tom) = state.tom.as_ref() else { return (1, 1) };
    let (line, start) = paragraph_of(tom, unit);
    (line + 1, (unit - start).max(0) as usize + 1)
}

fn paint(hwnd: HWND) {
    let Some(state) = doc_state(hwnd) else { return };
    let buffered = gfx::Buffered::begin(hwnd);
    let dc = buffered.dc;
    let theme = state.theme;
    let px = |value: i32| scale(value, dpi(hwnd));
    let client = buffered.rect;
    let status = status_rect(hwnd);
    let gutter = gutter_width(hwnd);
    gfx::fill(dc, &RECT { bottom: status.top, ..client }, theme.background);
    unsafe {
        if gutter > 0 {
            paint_gutter(state, dc, gutter, status.top);
        }
        if status.bottom > status.top {
            paint_status(state, dc, status, px);
        }
    }
    drop(buffered);
}

unsafe fn paint_gutter(state: &Doc, dc: HDC, width: i32, bottom: i32) {
    let Some(tom) = state.tom.as_ref() else { return };
    let theme = state.theme;
    unsafe {
        let previous = SelectObject(dc, state.gutter_font.into());
        let wrap = state.settings.word_wrap_files;
        let first = SendMessageW(state.edit, EM_GETFIRSTVISIBLELINE, None, None).0 as i32;
        // Unwrapped, a display line is a line, whose count is known. Asking the control makes it
        // lay out the whole text first, which in a big file takes most of a second.
        let count = if wrap { SendMessageW(state.edit, EM_GETLINECOUNT, None, None).0 as i32 } else { state.lines.max(1) as i32 };
        let caret_line = paragraph_of(tom, get_sel(state.edit).0).0 + 1;
        let mut tm = TEXTMETRICW::default();
        let _ = GetTextMetricsW(dc, &mut tm);
        let right = width - scale(14, dpi(state.self_handle.hwnd()));
        SetBkMode(dc, TRANSPARENT);
        let _ = SetTextAlign(dc, TA_RIGHT | TA_TOP);
        let draw = |value: usize, y: i32| {
            let color = if value == caret_line { theme.secondary } else { theme.tertiary.mix(theme.background, 0.25) };
            SetTextColor(dc, color.colorref());
            let digits: Vec<u16> = value.to_string().encode_utf16().collect();
            let _ = ExtTextOutW(dc, right, y, ETO_OPTIONS(0), None, PCWSTR(digits.as_ptr()), digits.len() as u32, None);
        };
        let top_of = |display: i32| {
            let unit = SendMessageW(state.edit, EM_LINEINDEX, Some(WPARAM(display as usize)), None).0 as i32;
            let mut point = POINTL::default();
            SendMessageW(state.edit, EM_POSFROMCHAR, Some(WPARAM(&mut point as *mut _ as usize)), Some(LPARAM(unit as isize)));
            point.y
        };
        if !wrap {
            // Unwrapped, every line of a file is one display line of one height, so two
            // questions to the control place them all. Asking per line costs most of a frame.
            let y0 = top_of(first);
            let height = if first + 1 < count { (top_of(first + 1) - y0).max(1) } else { tm.tmHeight.max(1) };
            let mut display = first;
            let mut y = y0;
            while display < count && y <= bottom {
                draw(display as usize + 1, y);
                display += 1;
                y += height;
            }
            SetTextAlign(dc, TA_LEFT | TA_TOP);
            SelectObject(dc, previous);
            return;
        }
        let mut number: Option<usize> = None;
        for display in first..count {
            let unit = SendMessageW(state.edit, EM_LINEINDEX, Some(WPARAM(display as usize)), None).0 as i32;
            let mut point = POINTL::default();
            SendMessageW(state.edit, EM_POSFROMCHAR, Some(WPARAM(&mut point as *mut _ as usize)), Some(LPARAM(unit as isize)));
            if point.y > bottom {
                break;
            }
            let starts = !wrap || unit == 0 || tom.Range(unit - 1, unit).and_then(|r| r.GetText()).is_ok_and(|t| t == "\r");
            if !starts {
                continue;
            }
            let value = match number {
                Some(n) => n + 1,
                None if wrap => paragraph_of(tom, unit).0 + 1,
                None => display as usize + 1,
            };
            number = Some(value);
            draw(value, point.y);
        }
        SetTextAlign(dc, TA_LEFT | TA_TOP);
        SelectObject(dc, previous);
    }
}

unsafe fn paint_status(state: &mut Doc, dc: HDC, rect: RECT, px: impl Fn(i32) -> i32) {
    let theme = state.theme;
    gfx::fill(dc, &rect, theme.background);
    gfx::fill(dc, &RECT { bottom: rect.top + px(1).max(1), ..rect }, theme.divider);
    unsafe {
        let previous = SelectObject(dc, state.status_font.into());
        let side = px(14);
        let mut left = rect.left + side;
        if let Some(vim) = state.vim.as_ref() {
            let name = vim.mode_name();
            let width = gfx::text_width(dc, name) + px(16);
            let pill = RECT { left, top: rect.top + px(7), right: left + width, bottom: rect.bottom - px(6) };
            let (fill, ink) = match vim.mode() {
                Mode::Normal => (theme.keycap, theme.text),
                Mode::Insert => (theme.accent, theme.on_accent),
                Mode::Visual | Mode::VisualLine => (theme.secondary, theme.on_accent),
            };
            gfx::round_rect(dc, &pill, px(8), fill);
            gfx::text(dc, name, &pill, ink, DT_CENTER);
            left += width + px(10);
            let detail = if let Some(prompt) = vim.prompt() {
                format!("{prompt}\u{258F}")
            } else if let Some(message) = vim.message() {
                message.to_string()
            } else {
                let mut detail = vim.pending();
                if let Some(register) = vim.recording() {
                    if !detail.is_empty() {
                        detail.push_str("   ");
                    }
                    detail.push_str(&format!("recording @{register}"));
                }
                detail
            };
            let color = if vim.prompt().is_some() { theme.text } else { theme.secondary };
            gfx::text(dc, &detail, &RECT { left, right: rect.right - px(360), ..rect }, color, DT_LEFT | DT_END_ELLIPSIS);
            left += gfx::text_width(dc, &detail).min(rect.right - px(360) - left).max(0) + px(12);
        }
        // Left: what's worth knowing about the save.
        let (message, color) = match (&state.kind, state.save_state) {
            (_, _) if state.notice.is_some() => (state.notice.clone().unwrap_or_default(), theme.secondary),
            (Kind::Note { .. }, SaveState::Failed) => ("Couldn't save. Trying again\u{2026}".to_string(), theme.danger),
            (Kind::File { .. }, _) if state.facts.lossy => ("Some characters couldn't be read".to_string(), theme.warning),
            (Kind::File { .. }, _) if state.facts.mixed_endings => ("Mixed line endings".to_string(), theme.tertiary),
            _ => (String::new(), theme.tertiary),
        };
        // Right: where the caret is, then what the file is.
        let (line, column) = caret_place(state);
        let mut items: Vec<(String, Option<StatusItem>)> = Vec::new();
        items.push((format!("Ln {line}, Col {column}"), None));
        match state.kind {
            Kind::Note { .. } => {
                items.push((format!("{} word{}", state.words, if state.words == 1 { "" } else { "s" }), None));
            }
            Kind::File { .. } => {
                if state.prose {
                    items.push((format!("{} words", state.words), None));
                }
                items.push((if state.spaces { format!("Spaces: {}", state.tab_size) } else { format!("Tab size: {}", state.tab_size) }, Some(StatusItem::Indent)));
                items.push((state.facts.encoding.name().to_string(), Some(StatusItem::Encoding)));
                items.push((state.facts.line_ending.name().to_string(), Some(StatusItem::LineEnding)));
                items.push((state.facts.language.name().to_string(), Some(StatusItem::Language)));
            }
        }
        let percent = zoom(state.edit);
        if percent != 100 {
            items.insert(1, (format!("{percent}%"), None));
        }
        state.status_hits.clear();
        let gap = px(18);
        let mut right = rect.right - side;
        for (label, item) in items.iter().rev() {
            let width = gfx::text_width(dc, label);
            if right - width < left {
                // A narrow window: what's nearest the edge matters most.
                break;
            }
            let area = RECT { left: right - width, right, ..rect };
            let mut ink = theme.tertiary;
            if let Some(item) = item {
                let hit = RECT { left: area.left - px(7), right: area.right + px(7), ..area };
                ink = theme.secondary;
                if state.status_hover == Some(*item) {
                    gfx::round_rect(dc, &RECT { top: hit.top + px(4), bottom: hit.bottom - px(3), ..hit }, px(10), theme.selection);
                    ink = theme.text;
                }
                state.status_hits.push((hit, *item));
            }
            gfx::text(dc, label, &area, ink, DT_RIGHT);
            right -= width + gap;
        }
        // The message has what's left over, and is cut short rather than drawn over.
        if right - left > px(48) {
            gfx::text(dc, &message, &RECT { left, right, ..rect }, color, DT_LEFT | DT_END_ELLIPSIS);
        }
        SelectObject(dc, previous);
    }
}

/// Keeps text off the edges. Prose sits in a readable column when the window is wide.
fn layout(hwnd: HWND) {
    let Some(state) = doc_state(hwnd) else { return };
    let mut rect = RECT::default();
    unsafe {
        let _ = GetClientRect(hwnd, &mut rect);
    }
    let gutter = gutter_width(hwnd);
    let height = (rect.bottom - status_height(hwnd)).max(1);
    let width = (rect.right - gutter).max(1);
    unsafe {
        let _ = SetWindowPos(state.edit, None, gutter, 0, width, height, SWP_NOZORDER | SWP_NOACTIVATE);
    }
    let dpi = dpi(hwnd);
    let scroll_bar = scale(18, dpi);
    let room = width - scroll_bar;
    // Notion-like air: a narrow centred column for prose, a little room after the line numbers for code.
    let margin = if state.prose { scale(40, dpi).max((room - scale(MAX_PROSE_DIP, dpi)) / 2) } else { scale(if gutter > 0 { 12 } else { 16 }, dpi) };
    let area = RECT { left: margin, top: scale(if state.prose { 36 } else { 12 }, dpi), right: (room - if state.prose { margin } else { 0 }).max(margin + 1), bottom: height };
    unsafe {
        SendMessageW(state.edit, EM_SETRECT, Some(WPARAM(0)), Some(LPARAM(&area as *const RECT as isize)));
        // The margins too: the control leaves what was drawn there when the text moves in.
        let _ = InvalidateRect(Some(state.edit), None, true);
        let _ = InvalidateRect(Some(hwnd), None, false);
    }
}

/// The text's right-click menu, at a point in the editor.
fn text_menu(hwnd: HWND, x: i32, y: i32) {
    let Some(state) = doc_state(hwnd) else { return };
    let edit = state.edit;
    let mut range = CHARRANGE::default();
    unsafe {
        SendMessageW(edit, EM_EXGETSEL, None, Some(LPARAM(&mut range as *mut _ as isize)));
    }
    let menu = crate::menu::Menu::new();
    if range.cpMin != range.cpMax {
        menu.item(1, "Cut\tCtrl+X", false).item(2, "Copy\tCtrl+C", false);
    } else {
        menu.disabled(1, "Cut\tCtrl+X").disabled(2, "Copy\tCtrl+C");
    }
    menu.item(3, "Paste\tCtrl+V", false).separator().item(4, "Select all\tCtrl+A", false);
    let chosen = menu.show(edit, x, y, crate::menu::Corner::TopLeft);
    drop(menu);
    let Some(state) = doc_state(hwnd) else { return };
    match chosen {
        1 => copy(state, true),
        2 => copy(state, false),
        3 if state.formatted => paste_formatted(hwnd),
        3 => paste(state.edit),
        4 => unsafe {
            let all = CHARRANGE { cpMin: 0, cpMax: -1 };
            SendMessageW(state.edit, EM_EXSETSEL, None, Some(LPARAM(&all as *const _ as isize)));
        },
        _ => return,
    }
    refresh_status(hwnd);
}

fn status_click(hwnd: HWND, x: i32, y: i32) {
    let Some(state) = doc_state(hwnd) else { return };
    let Some((place, item)) = state.status_hits.iter().find(|(r, _)| x >= r.left && x < r.right && y >= r.top && y < r.bottom).copied() else { return };
    let menu = crate::menu::Menu::new();
    let add = |id: usize, label: &str, checked: bool| {
        menu.item(id, label, checked);
    };
    let separator = || {
        menu.separator();
    };
    match item {
        StatusItem::Encoding => {
            menu.heading("Reopen with encoding");
            for (index, encoding) in Encoding::ALL.iter().enumerate() {
                add(100 + index, encoding.name(), false);
            }
            separator();
            menu.heading("Save with encoding");
            for (index, encoding) in Encoding::ALL.iter().enumerate() {
                add(200 + index, encoding.name(), *encoding == state.facts.encoding);
            }
        }
        StatusItem::LineEnding => {
            for (index, ending) in [LineEnding::Crlf, LineEnding::Lf, LineEnding::Cr].iter().enumerate() {
                let label = match ending {
                    LineEnding::Crlf => "CRLF (Windows)",
                    LineEnding::Lf => "LF (macOS, Linux)",
                    LineEnding::Cr => "CR (classic Mac)",
                };
                add(300 + index, label, *ending == state.facts.line_ending);
            }
        }
        StatusItem::Language => {
            for (index, language) in Language::ALL.iter().enumerate() {
                add(400 + index, language.name(), *language == state.facts.language);
            }
        }
        StatusItem::Indent => {
            add(500, "Indent with spaces", state.spaces);
            add(501, "Indent with tabs", !state.spaces);
            separator();
            for size in Settings::TAB_SIZES {
                add(510 + size as usize, &format!("Tab size: {size}"), state.tab_size == size);
            }
        }
    }
    // Above the status bar, under the item that was clicked.
    let chosen = menu.show(hwnd, place.right, place.top - scale(4, dpi(hwnd)), crate::menu::Corner::BottomRight);
    drop(menu);
    let Some(state) = doc_state(hwnd) else { return };
    match chosen {
        100..=199 => {
            if let Some(encoding) = Encoding::ALL.get(chosen - 100) {
                reopen_with(hwnd, *encoding);
            }
        }
        200..=299 => {
            if let Some(encoding) = Encoding::ALL.get(chosen - 200) {
                if state.facts.encoding != *encoding {
                    state.facts.encoding = *encoding;
                    mark_changed(hwnd);
                }
            }
        }
        300..=302 => {
            let ending = [LineEnding::Crlf, LineEnding::Lf, LineEnding::Cr][chosen - 300];
            if state.facts.line_ending != ending || state.facts.mixed_endings {
                state.facts.line_ending = ending;
                state.facts.mixed_endings = false;
                mark_changed(hwnd);
            }
        }
        400..=499 => {
            if let Some(language) = Language::ALL.get(chosen - 400) {
                set_language(hwnd, *language);
            }
        }
        500 | 501 => {
            state.spaces = chosen == 500;
        }
        510..=530 => {
            state.tab_size = (chosen - 510) as u8;
            apply_tab_stops(state);
        }
        _ => {}
    }
    refresh_status(hwnd);
}

/// A change that isn't to the text, such as the line endings, still needs saving.
pub fn mark_changed(hwnd: HWND) {
    if let Some(state) = doc_state(hwnd) {
        state.dirty = true;
        state.tell_main();
    }
}

fn set_language(hwnd: HWND, language: Language) {
    let Some(state) = doc_state(hwnd) else { return };
    if state.facts.language == language {
        return;
    }
    state.facts.language = language;
    let prose = language == Language::Markdown;
    if prose != state.prose {
        state.prose = prose;
        reset_fonts(state);
    }
    state.styler.clear();
    state.pending.clear();
    restyle(hwnd, true);
    apply_wrap(state);
    layout(hwnd);
}

fn reopen_with(hwnd: HWND, encoding: Encoding) {
    let Some(state) = doc_state(hwnd) else { return };
    let Kind::File { path: Some(path) } = state.kind.clone() else { return };
    let question = "Reopen this file with another encoding?\n\nYour unsaved changes will be lost.";
    if state.dirty && !crate::dialog::confirm(hwnd, question, "Reopen", "Cancel", true) {
        return;
    }
    let stamp = file_stamp(&path);
    let Ok(bytes) = std::fs::read(&path) else { return };
    let decoded = text_file::decode_as(&bytes, encoding);
    load_file(hwnd, decoded, stamp);
}

unsafe extern "system" fn doc_proc(hwnd: HWND, message: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    unsafe {
        match message {
            WM_SIZE => {
                layout(hwnd);
                style_visible(hwnd);
                LRESULT(0)
            }
            WM_PAINT => {
                paint(hwnd);
                LRESULT(0)
            }
            WM_ERASEBKGND => LRESULT(1),
            WM_SETFOCUS => {
                if let Some(state) = doc_state(hwnd) {
                    let _ = SetFocus(Some(state.edit));
                }
                LRESULT(0)
            }
            WM_LBUTTONDOWN => {
                status_click(hwnd, crate::util::loword(lparam.0), crate::util::hiword(lparam.0));
                LRESULT(0)
            }
            WM_MOUSEMOVE => {
                let (x, y) = (crate::util::loword(lparam.0), crate::util::hiword(lparam.0));
                if let Some(state) = doc_state(hwnd) {
                    let over = state.status_hits.iter().find(|(r, _)| x >= r.left && x < r.right && y >= r.top && y < r.bottom).map(|(_, item)| *item);
                    if over != state.status_hover {
                        state.status_hover = over;
                        refresh_status(hwnd);
                    }
                    crate::util::track_leave(hwnd);
                }
                LRESULT(0)
            }
            crate::util::WM_MOUSELEAVE => {
                if doc_state(hwnd).is_some_and(|state| state.status_hover.take().is_some()) {
                    refresh_status(hwnd);
                }
                LRESULT(0)
            }
            WM_SETCURSOR => {
                let mut point = POINT::default();
                let _ = GetCursorPos(&mut point);
                let _ = ScreenToClient(hwnd, &mut point);
                let on_item = doc_state(hwnd).is_some_and(|s| s.status_hits.iter().any(|(r, _)| point.x >= r.left && point.x < r.right && point.y >= r.top && point.y < r.bottom));
                let _ = SetCursor(LoadCursorW(None, if on_item { IDC_HAND } else { IDC_ARROW }).ok());
                LRESULT(1)
            }
            WM_COMMAND => {
                let code = (wparam.0 >> 16) as u32;
                if code == EN_CHANGE {
                    if let Some(state) = doc_state(hwnd) {
                        if !state.styling {
                            let was_dirty = state.dirty;
                            state.edits += 1;
                            state.check_kinds |= !state.typing;
                            state.dirty = true;
                            state.notice = None;
                            if state.is_note() {
                                let _ = SetTimer(Some(hwnd), TIMER_AUTOSAVE, AUTOSAVE_MS, None);
                            }
                            if !was_dirty {
                                state.tell_main();
                            }
                            if !state.restyle_posted {
                                state.restyle_posted = true;
                                if text_length(state.edit) > QUICK_LIMIT {
                                    // A long file: colour once typing pauses.
                                    let _ = SetTimer(Some(hwnd), TIMER_RESTYLE, 150, None);
                                } else {
                                    let _ = PostMessageW(Some(hwnd), WM_DOC_RESTYLE, WPARAM(0), LPARAM(0));
                                }
                            }
                            refresh_gutter(hwnd);
                        }
                    }
                } else if code == EN_VSCROLL || code == EN_UPDATE {
                    refresh_gutter(hwnd);
                }
                LRESULT(0)
            }
            WM_NOTIFY => {
                let header = &*(lparam.0 as *const NMHDR);
                if header.code == EN_SELCHANGE {
                    refresh_status(hwnd);
                    refresh_gutter(hwnd);
                } else if header.code == EN_DROPFILES {
                    let drop = &*(lparam.0 as *const ENDROPFILES);
                    if let Some(state) = doc_state(hwnd) {
                        let _ = PostMessageW(Some(state.main), WM_DOC_DROP, WPARAM(hwnd.0 as usize), LPARAM(drop.hDrop.0 as isize));
                    }
                    // Nothing goes into the text: the files open in tabs.
                    return LRESULT(1);
                }
                LRESULT(0)
            }
            WM_DOC_FRAME => {
                frames::taken(hwnd);
                glide_step(hwnd);
                LRESULT(0)
            }
            WM_DOC_RESTYLE => {
                restyle(hwnd, wparam.0 != 0);
                refresh_status(hwnd);
                refresh_gutter(hwnd);
                LRESULT(0)
            }
            WM_TIMER => {
                match wparam.0 {
                    TIMER_AUTOSAVE => {
                        if let Some(state) = doc_state(hwnd) {
                            state.save_note_now();
                        }
                    }
                    // Colouring the rest of the file waits while the view glides, so every
                    // frame of the glide is quick.
                    TIMER_STYLE if doc_state(hwnd).is_some_and(|state| state.glide.is_some()) => {}
                    TIMER_STYLE => {
                        let done = doc_state(hwnd).is_none_or(|state| {
                            let len = state.pending.len();
                            // A few milliseconds at a time, so typing and scrolling never wait long.
                            style_pending(state, 0..len, STYLE_CHUNK, Some(Instant::now() + std::time::Duration::from_millis(6)));
                            state.pending_count == 0
                        });
                        if done {
                            let _ = KillTimer(Some(hwnd), TIMER_STYLE);
                        }
                    }
                    TIMER_RESTYLE => {
                        restyle(hwnd, false);
                        refresh_status(hwnd);
                    }
                    _ => {}
                }
                LRESULT(0)
            }
            WM_NOTE_SAVED => {
                // Windows reuses handles, so this may be about a tab that has closed.
                if let Some(state) = doc_state(hwnd).filter(|state| matches!(state.kind, Kind::Note { id } if id as isize == lparam.0)) {
                    // After a failure the saver keeps trying, and says when it worked.
                    state.save_state = if wparam.0 != 0 { SaveState::Saved } else { SaveState::Failed };
                    state.tell_main();
                    refresh_status(hwnd);
                }
                LRESULT(0)
            }
            WM_DESTROY => {
                frames::stop(hwnd);
                let pointer = SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0) as *mut Doc;
                if !pointer.is_null() {
                    let state = Box::from_raw(pointer);
                    let fonts = [state.font, state.status_font, state.gutter_font];
                    // The text object model's objects go before the control and its fonts do.
                    drop(state);
                    for font in fonts {
                        let _ = DeleteObject(font.into());
                    }
                }
                LRESULT(0)
            }
            _ => DefWindowProcW(hwnd, message, wparam, lparam),
        }
    }
}

fn register_class() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| unsafe {
        let class = WNDCLASSW {
            lpfnWndProc: Some(doc_proc),
            hInstance: GetModuleHandleW(None).unwrap_or_default().into(),
            lpszClassName: CLASS,
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            ..Default::default()
        };
        RegisterClassW(&class);
    });
}

/// The file as it is now. Taken before the file is read, so a change made while it's being read or
/// asked about is noticed afterwards.
pub fn file_stamp(path: &str) -> Option<Stamp> {
    let meta = std::fs::metadata(path).ok()?;
    Some((meta.modified().ok()?, meta.len()))
}

/// Fonts for the text, status bar and line numbers, at the sizes the settings give.
fn reset_fonts(state: &mut Doc) {
    let dpi = dpi(state.self_handle.hwnd());
    unsafe {
        let _ = DeleteObject(state.font.into());
        let _ = DeleteObject(state.gutter_font.into());
    }
    let face = if state.prose { gfx::ui_face() } else { gfx::mono_face() };
    let size = state.text_size() as i32;
    state.font = gfx::create_font(face, scale(size, dpi), 400);
    state.gutter_font = gfx::create_font(gfx::mono_face(), scale(state.settings.code_text_size as i32, dpi), 400);
    keeping_formatting(state, |state| {
        unsafe {
            SendMessageW(state.edit, WM_SETFONT, Some(WPARAM(state.font.0 as usize)), Some(LPARAM(0)));
        }
        set_default_format(state);
    });
    state.styler.clear();
}

/// Makes a change that resets how all the text looks, then puts back a formatted note's bold,
/// italic, strikethrough and code. The note is saved from what the control holds, so without
/// this they'd be gone from the note too. None of it can be undone or counts as an edit.
fn keeping_formatting(state: &mut Doc, change: impl FnOnce(&Doc)) {
    let lines = if state.formatted { read_lines(state) } else { Vec::new() };
    let styling = std::mem::replace(&mut state.styling, true);
    let tom = state.tom.clone();
    unsafe {
        if let Some(tom) = tom.as_ref() {
            let _ = tom.Undo(tomSuspend.0);
        }
        change(state);
        if let Some(tom) = tom.as_ref() {
            let _ = tom.Freeze();
            apply_lines(tom, 0, &lines, true);
            let _ = tom.Unfreeze();
            let _ = tom.Undo(tomResume.0);
        }
    }
    state.styling = styling;
}

/// What text looks like before it's styled, and what typing into an empty document gives.
fn set_default_format(state: &Doc) {
    let face = if state.prose { gfx::ui_face() } else { gfx::mono_face() };
    let mut format = CHARFORMAT2W::default();
    format.Base.cbSize = std::mem::size_of::<CHARFORMAT2W>() as u32;
    format.Base.dwMask = CFM_COLOR | CFM_FACE | CFM_SIZE | CFM_BOLD | CFM_ITALIC | CFM_UNDERLINE | CFM_STRIKEOUT | CFM_BACKCOLOR;
    format.Base.dwEffects = CFE_AUTOBACKCOLOR;
    format.Base.crTextColor = state.theme.body_text.colorref();
    format.Base.yHeight = (state.text_size() * 15.0) as i32;
    for (slot, unit) in format.Base.szFaceName.iter_mut().zip(face.encode_utf16().take(31)) {
        *slot = unit;
    }
    unsafe {
        SendMessageW(state.edit, EM_SETBKGNDCOLOR, Some(WPARAM(0)), Some(LPARAM(state.theme.background.colorref().0 as isize)));
        for scope in [SCF_DEFAULT, SCF_ALL] {
            SendMessageW(state.edit, EM_SETCHARFORMAT, Some(WPARAM(scope as usize)), Some(LPARAM(&format as *const _ as isize)));
        }
        let _ = SetWindowTheme(state.edit, if state.theme.dark { w!("DarkMode_Explorer") } else { w!("Explorer") }, PCWSTR::null());
    }
    apply_tab_stops(state);
}

/// A tab is `tab_size` spaces wide.
fn apply_tab_stops(state: &Doc) {
    let Some(tom) = state.tom.as_ref() else { return };
    // A fixed-width character is about 0.6 of the text size.
    let points = state.text_size() * 0.75 * 0.6 * state.tab_size as f32;
    unsafe {
        let _ = tom.SetDefaultTabStop(points);
    }
}

fn apply_wrap(state: &Doc) {
    let wrap = if state.prose { state.settings.word_wrap_notes } else { state.settings.word_wrap_files };
    unsafe {
        SendMessageW(state.edit, EM_SETTARGETDEVICE, Some(WPARAM(0)), Some(LPARAM(if wrap { 0 } else { 1 })));
        // RichEdit shows and hides its own scroll bar; changing the window's style doesn't.
        SendMessageW(state.edit, EM_SHOWSCROLLBAR, Some(WPARAM(SB_HORZ.0 as usize)), Some(LPARAM(!wrap as isize)));
    }
}

/// The indentation a file already uses: tabs if more lines start with one than with spaces.
fn detect_indent(text: &str, default_size: u8, default_spaces: bool) -> (u8, bool) {
    let (mut tabs, mut spaces) = (0, 0);
    let mut widths = [0usize; 9];
    for line in text.lines().take(2000) {
        if line.starts_with('\t') {
            tabs += 1;
        } else if line.starts_with("  ") {
            spaces += 1;
            let width = line.chars().take_while(|c| *c == ' ').count();
            for size in [2, 4, 8] {
                if width % size == 0 {
                    widths[size] += 1;
                }
            }
        }
    }
    if tabs == 0 && spaces == 0 {
        return (default_size, default_spaces);
    }
    if tabs > spaces {
        return (default_size, false);
    }
    // The biggest step that most indented lines fit.
    let size = [8usize, 4, 2].into_iter().find(|&s| widths[s] * 10 >= spaces * 9).unwrap_or(2);
    (size as u8, true)
}

/// Puts a file's text in, as it was read.
fn load_file(hwnd: HWND, decoded: Decoded, stamp: Option<Stamp>) {
    let Some(state) = doc_state(hwnd) else { return };
    state.facts.encoding = decoded.encoding;
    state.facts.line_ending = decoded.line_ending;
    state.facts.mixed_endings = decoded.mixed_endings;
    state.facts.lossy = decoded.lossy;
    state.facts.stamp = stamp;
    let (size, spaces) = detect_indent(&decoded.text, state.settings.tab_size, state.settings.insert_spaces);
    state.tab_size = size;
    state.spaces = spaces;
    state.plain = decoded.text.len() > COLOUR_LIMIT;
    put_text(hwnd, &decoded.text);
    if let Some(state) = doc_state(hwnd) {
        // The control may not keep everything it's given. Saving asks first if it didn't.
        state.facts.lossy |= !state.formatted && state.body() != decoded.text;
        // A backup of the text that was here before isn't one of this.
        state.edits += 1;
        state.dirty = false;
        state.tell_main();
    }
}

/// Replaces everything in the control without it counting as an edit, and styles it.
fn put_text(hwnd: HWND, text: &str) {
    let Some(state) = doc_state(hwnd) else { return };
    state.styling = true;
    unsafe {
        SendMessageW(state.edit, EM_SETEVENTMASK, None, Some(LPARAM(0)));
    }
    let caret = get_sel(state.edit).0;
    state.stand_ins = StandIns::for_text(text);
    let text = &state.stand_ins.put_in(text.to_string());
    if state.formatted {
        let lines = rt::from_markdown(text);
        let shown = lines.iter().map(|l| l.text.as_str()).collect::<Vec<_>>().join("\n");
        set_text(state.edit, &shown);
        if let Some(tom) = state.tom.as_ref() {
            unsafe {
                let _ = tom.Undo(tomSuspend.0);
                apply_lines(tom, 0, &lines, true);
                let _ = tom.Undo(tomResume.0);
            }
        }
    } else {
        set_text(state.edit, text);
    }
    unsafe {
        SendMessageW(state.edit, EM_EMPTYUNDOBUFFER, None, None);
    }
    state.styler.clear();
    state.pending.clear();
    state.pending_count = 0;
    state.styling = false;
    restyle(hwnd, true);
    let Some(state) = doc_state(hwnd) else { return };
    let length = text_length(state.edit) as i32;
    set_sel(state.edit, caret.min(length), caret.min(length));
    unsafe {
        SendMessageW(state.edit, EM_SETEVENTMASK, None, Some(LPARAM((ENM_CHANGE | ENM_SELCHANGE | ENM_SCROLL | ENM_UPDATE | ENM_DROPFILES) as isize)));
    }
    if state.vim.is_some() {
        show_vim(hwnd);
    }
    refresh_status(hwnd);
    refresh_gutter(hwnd);
}

/// Opens a document as a child of `parent`. It starts hidden; the caller shows it.
pub fn create(parent: HWND, context: &Context, kind: Kind, content: Content) -> Option<HWND> {
    unsafe {
        // Windows loads the rich text control only for people who open something.
        if GetModuleHandleW(w!("msftedit.dll")).is_err() && crate::util::load_system(w!("msftedit.dll")).is_err() {
            return None;
        }
        register_class();
        let hwnd = CreateWindowExW(WINDOW_EX_STYLE(0), CLASS, w!(""), WS_CHILD | WS_CLIPCHILDREN, 0, 0, 100, 100, Some(parent), None, None, None).ok()?;
        let style = WS_CHILD | WS_VISIBLE | WS_VSCROLL | WS_HSCROLL | WINDOW_STYLE((ES_MULTILINE | ES_AUTOVSCROLL | ES_AUTOHSCROLL | ES_WANTRETURN | ES_NOHIDESEL) as u32);
        let edit = CreateWindowExW(WINDOW_EX_STYLE(0), w!("RICHEDIT50W"), w!(""), style, 0, 0, 100, 100, Some(hwnd), None, None, None).ok()?;
        // Rich text only so parts can look different. It has to be set while the control is empty.
        SendMessageW(edit, EM_SETTEXTMODE, Some(WPARAM((TM_RICHTEXT.0 | TM_MULTILEVELUNDO.0) as usize)), None);
        SendMessageW(edit, EM_SETUNDOLIMIT, Some(WPARAM(1000)), None);
        // No practical limit on length. The default is only 32k characters.
        SendMessageW(edit, EM_EXLIMITTEXT, None, Some(LPARAM(isize::MAX)));
        // No automatic fonts for other keyboards, so code stays in its fixed-width face.
        let options = SendMessageW(edit, EM_GETLANGOPTIONS, None, None).0 as u32;
        SendMessageW(edit, EM_SETLANGOPTIONS, None, Some(LPARAM((options & !(IMF_AUTOKEYBOARD | IMF_AUTOFONT)) as isize)));
        DragAcceptFiles(edit, true);
        let tom = text_document(edit);
        let (facts, prose, formatted) = match (&kind, &content) {
            (Kind::Note { .. }, _) => (FileFacts::default(), true, context.settings.format_as_you_type && tom.is_some()),
            (Kind::File { path }, _) => {
                let language = path.as_deref().map(Language::for_name).unwrap_or(Language::Plain);
                (FileFacts { language, ..FileFacts::default() }, language == Language::Markdown, false)
            }
        };
        let original = SetWindowLongPtrW(edit, GWLP_WNDPROC, edit_proc as *const () as isize);
        let vim = context.settings.vim.then(|| Vim::new(if matches!(content, Content::Empty) { Mode::Insert } else { Mode::Normal }));
        let dpi = GetDpiForWindow(hwnd);
        let title = match (&kind, &content) {
            (Kind::Note { .. }, Content::Note(body)) => note_title(body),
            (Kind::Note { .. }, _) => "Untitled note".to_string(),
            (kind, _) => file_title(kind),
        };
        let state = Box::new(Doc {
            kind,
            facts,
            edit,
            stand_ins: StandIns::default(),
            font: HFONT::default(),
            status_font: gfx::create_font(gfx::ui_face(), scale(12, dpi), 400),
            gutter_font: HFONT::default(),
            dirty: false,
            save_state: SaveState::Saved,
            original_edit_proc: original,
            self_handle: SendHwnd::new(hwnd),
            main: context.main,
            saver: context.saver.clone(),
            theme: context.theme,
            settings: context.settings.clone(),
            tom,
            formatted,
            prose,
            styler: Styler::default(),
            styling: false,
            typing: false,
            check_kinds: true,
            restyle_posted: false,
            seen_scroll: 0,
            glide: None,
            pending: Vec::new(),
            pending_count: 0,
            plain: false,
            text: String::new(),
            words: 0,
            lines: 1,
            vim,
            caret: 0,
            shown: (-1, -1),
            swallow_char: false,
            tab_size: context.settings.tab_size,
            spaces: context.settings.insert_spaces,
            title,
            status_hits: Vec::new(),
            status_hover: None,
            notice: None,
            edits: 0,
        });
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, Box::into_raw(state) as isize);
        let state = doc_state(hwnd)?;
        reset_fonts(state);
        apply_wrap(state);
        match content {
            Content::Note(body) => put_text(hwnd, body),
            Content::File(decoded, stamp) => load_file(hwnd, decoded, stamp),
            Content::Empty => put_text(hwnd, ""),
        }
        layout(hwnd);
        Some(hwnd)
    }
}

// --- What the main window asks of a document ------------------------------------------------

pub fn info(hwnd: HWND) -> Option<Info> {
    let state = doc_state(hwnd)?;
    let title = match &state.kind {
        Kind::Note { .. } => state.title.clone(),
        kind => file_title(kind),
    };
    Some(Info { title, dirty: state.dirty && !state.is_note(), failed: state.save_state == SaveState::Failed })
}

pub fn focus(hwnd: HWND) {
    if let Some(state) = doc_state(hwnd) {
        unsafe {
            let _ = SetFocus(Some(state.edit));
        }
    }
}

pub fn edit_of(hwnd: HWND) -> Option<HWND> {
    doc_state(hwnd).map(|state| state.edit)
}

/// Saves a note now, rather than after the pause.
pub fn flush_note(hwnd: HWND) {
    if let Some(state) = doc_state(hwnd) {
        state.save_note_now();
    }
}

/// A note's id, if this is one.
pub fn note_id(hwnd: HWND) -> Option<i64> {
    match doc_state(hwnd)?.kind {
        Kind::Note { id } => Some(id),
        _ => None,
    }
}

pub fn file_path(hwnd: HWND) -> Option<String> {
    match &doc_state(hwnd)?.kind {
        Kind::File { path } => path.clone(),
        _ => None,
    }
}

pub fn is_dirty(hwnd: HWND) -> bool {
    doc_state(hwnd).is_some_and(|state| state.dirty)
}

/// The text as Markdown for a note, or as it stands for a file, with `\n` between lines.
pub fn content(hwnd: HWND) -> String {
    doc_state(hwnd).map(|state| state.body()).unwrap_or_default()
}

pub enum SaveError {
    /// Saving needs somewhere to go first.
    NeedsPath,
    /// The encoding can't hold a character; offer UTF-8.
    Unencodable { character: char, line: usize },
    /// Some of the file couldn't be read, and saving over it would lose that for good.
    Unread,
    Io(String),
}

/// Writes a file to its path, or to `path` if one's given ("Save as"), keeping its encoding and
/// line endings. A file is written beside itself and swapped in, so a failed write leaves the
/// old file as it was. A file that couldn't all be read is only saved over if that's been
/// `agreed`.
pub fn save_file(hwnd: HWND, path: Option<&str>, agreed: bool) -> Result<(), SaveError> {
    let Some(state) = doc_state(hwnd) else { return Err(SaveError::Io("The document is gone.".into())) };
    let target = match (path, &state.kind) {
        (Some(path), _) => path.to_string(),
        (None, Kind::File { path: Some(path) }) => path.clone(),
        _ => return Err(SaveError::NeedsPath),
    };
    let own = matches!(&state.kind, Kind::File { path: Some(own) } if own.eq_ignore_ascii_case(&target));
    // "Save as" can reach the same file by another way, such as a link to it.
    let same = || match &state.kind {
        Kind::File { path: Some(path) } => std::fs::canonicalize(path).is_ok_and(|path| std::fs::canonicalize(&target).is_ok_and(|target| path == target)),
        _ => false,
    };
    if state.facts.lossy && !agreed && (own || same()) {
        return Err(SaveError::Unread);
    }
    let text = state.body();
    let bytes = text_file::encode(&text, state.facts.encoding, state.facts.line_ending).map_err(|e| SaveError::Unencodable { character: e.character, line: e.line })?;
    let before = file_stamp(&target);
    if let Err(error) = crate::files::write_replacing(&target, &bytes) {
        // Putting the old text back changes the file's time, which isn't another program's doing.
        if error.touched && own && before.is_some() && before == state.facts.stamp {
            state.facts.stamp = file_stamp(&target);
        }
        // The file may be damaged or gone now, and this tab the only place with its text.
        let gone = before.is_some() && file_stamp(&target).is_none();
        if own && (error.touched || gone) {
            mark_changed(hwnd);
        }
        return Err(SaveError::Io(error.to_string()));
    }
    let renamed = path.is_some() && !matches!(&state.kind, Kind::File { path: Some(p) } if p.eq_ignore_ascii_case(&target));
    state.kind = Kind::File { path: Some(target.clone()) };
    state.facts.stamp = file_stamp(&target);
    state.facts.mixed_endings = false;
    state.facts.lossy = false;
    state.dirty = false;
    if renamed {
        let language = Language::for_name(&target);
        set_language(hwnd, language);
    }
    if let Some(state) = doc_state(hwnd) {
        state.notice = Some("Saved".into());
        state.tell_main();
    }
    refresh_status(hwnd);
    Ok(())
}

pub fn set_encoding(hwnd: HWND, encoding: Encoding) {
    if let Some(state) = doc_state(hwnd) {
        state.facts.encoding = encoding;
    }
}

/// What happened to a file on disk since it was last read or written.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Disk {
    Same,
    Changed,
    Gone,
}

pub fn check_disk(hwnd: HWND) -> Disk {
    let Some(state) = doc_state(hwnd) else { return Disk::Same };
    let Kind::File { path: Some(path) } = &state.kind else { return Disk::Same };
    match (file_stamp(path), state.facts.stamp) {
        (None, Some(_)) => Disk::Gone,
        (Some(now), then) if Some(now) != then => Disk::Changed,
        _ => Disk::Same,
    }
}

/// Takes in what's on disk now, keeping the caret where it was.
pub fn reload(hwnd: HWND) -> bool {
    let Some(path) = file_path(hwnd) else { return false };
    let stamp = file_stamp(&path);
    let Ok(bytes) = std::fs::read(&path) else { return false };
    let Some(state) = doc_state(hwnd) else { return false };
    let decoded = text_file::decode_again(&bytes, state.facts.encoding);
    let first_line = unsafe { SendMessageW(state.edit, EM_GETFIRSTVISIBLELINE, None, None).0 };
    load_file(hwnd, decoded, stamp);
    if let Some(state) = doc_state(hwnd) {
        unsafe {
            SendMessageW(state.edit, EM_LINESCROLL, Some(WPARAM(0)), Some(LPARAM(first_line)));
        }
        state.notice = Some("Reloaded: the file changed on disk".into());
    }
    refresh_status(hwnd);
    true
}

/// Remembers the file as it was at `seen`, after the user chose to keep their version. A change
/// since then is asked about too.
pub fn accept_disk(hwnd: HWND, seen: Option<Stamp>) {
    if let Some(state) = doc_state(hwnd) {
        state.facts.stamp = seen;
    }
}

/// The file as it was last read or written, for the session. All zero if it had gone.
pub fn stamp(hwnd: HWND) -> Option<FileStamp> {
    let Some((time, length)) = doc_state(hwnd)?.facts.stamp else { return Some(FileStamp::default()) };
    let since = time.duration_since(SystemTime::UNIX_EPOCH).ok()?;
    Some(FileStamp { seconds: since.as_secs(), nanos: since.subsec_nanos(), length })
}

/// Unsaved text comes from the file as it was at `stamp`, so a change since then is asked about.
pub fn set_stamp(hwnd: HWND, stamp: FileStamp) {
    if let Some(state) = doc_state(hwnd) {
        let since = std::time::Duration::from_secs(stamp.seconds).checked_add(std::time::Duration::from_nanos(stamp.nanos.into()));
        let time = since.and_then(|since| SystemTime::UNIX_EPOCH.checked_add(since)).filter(|_| stamp != FileStamp::default());
        state.facts.stamp = time.map(|time| (time, stamp.length));
    }
}

/// Whether some of the file couldn't be read, so saving over it would lose that.
pub fn is_unread(hwnd: HWND) -> bool {
    doc_state(hwnd).is_some_and(|state| state.facts.lossy)
}

/// Remembers that, for unsaved text from a file that was read another way last time.
pub fn set_unread(hwnd: HWND) {
    if let Some(state) = doc_state(hwnd) {
        state.facts.lossy = true;
    }
    refresh_status(hwnd);
}

/// Text restored from a backup, which still needs saving.
pub fn restore_unsaved(hwnd: HWND, text: &str) {
    put_text(hwnd, text);
    mark_changed(hwnd);
}

/// Where the caret is, in UTF-16 units.
pub fn caret(hwnd: HWND) -> u32 {
    doc_state(hwnd).map(|state| get_sel(state.edit).0.max(0) as u32).unwrap_or(0)
}

pub fn set_caret(hwnd: HWND, unit: u32) {
    let Some(state) = doc_state(hwnd) else { return };
    let unit = (unit as usize).min(text_length(state.edit)) as i32;
    set_sel(state.edit, unit, unit);
    state.caret = chars_at(&state.text, unit);
    unsafe {
        SendMessageW(state.edit, EM_SCROLLCARET, None, None);
    }
    if state.vim.is_some() {
        show_vim(hwnd);
    }
    style_visible(hwnd);
}

pub fn set_theme(hwnd: HWND, theme: Theme) {
    let Some(state) = doc_state(hwnd) else { return };
    // Windows says its colours changed more often than they do.
    if state.theme == theme {
        return;
    }
    state.theme = theme;
    // New colours aren't an edit: the file is no more unsaved than it was.
    keeping_formatting(state, set_default_format);
    state.styler.clear();
    state.pending.clear();
    restyle(hwnd, true);
    unsafe {
        let _ = InvalidateRect(Some(hwnd), None, false);
    }
}

/// Takes in changed settings. Switching formatting on or off reloads a note in the new form.
pub fn apply_settings(hwnd: HWND, settings: &Settings) {
    let Some(state) = doc_state(hwnd) else { return };
    let old = std::mem::replace(&mut state.settings, settings.clone());
    if settings.vim != old.vim {
        state.vim = settings.vim.then(|| Vim::new(Mode::Normal));
        if state.vim.is_some() {
            state.caret = chars_at(&state.text, get_sel(state.edit).0);
            show_vim(hwnd);
        }
    }
    let Some(state) = doc_state(hwnd) else { return };
    if state.is_note() && settings.format_as_you_type != old.format_as_you_type {
        let body = state.body();
        state.formatted = settings.format_as_you_type && state.tom.is_some();
        let dirty = state.dirty;
        put_text(hwnd, &body);
        if let Some(state) = doc_state(hwnd) {
            state.dirty = dirty;
        }
    }
    let Some(state) = doc_state(hwnd) else { return };
    if settings.note_text_size != old.note_text_size || settings.code_text_size != old.code_text_size {
        reset_fonts(state);
        state.pending.clear();
        restyle(hwnd, true);
    }
    let Some(state) = doc_state(hwnd) else { return };
    apply_wrap(state);
    layout(hwnd);
    refresh_status(hwnd);
}

#[derive(Clone, Copy, Debug, Default)]
pub struct FindOptions {
    pub match_case: bool,
    pub whole_word: bool,
}

fn find_from(edit: HWND, query: &[u16], from: i32, forward: bool, options: FindOptions) -> Option<(i32, i32)> {
    let mut flags = if forward { FR_DOWN.0 } else { 0 };
    if options.match_case {
        flags |= FR_MATCHCASE.0;
    }
    if options.whole_word {
        flags |= FR_WHOLEWORD.0;
    }
    let mut find = FINDTEXTEXW { chrg: CHARRANGE { cpMin: from, cpMax: if forward { -1 } else { 0 } }, lpstrText: PCWSTR(query.as_ptr()), chrgText: CHARRANGE::default() };
    let found = unsafe { SendMessageW(edit, EM_FINDTEXTEXW, Some(WPARAM(flags as usize)), Some(LPARAM(&mut find as *mut _ as isize))).0 };
    (found >= 0).then_some((find.chrgText.cpMin, find.chrgText.cpMax))
}

/// Finds the next (or previous) match after the selection, going round the end. Returns whether
/// there was one, and which match it is out of how many.
pub fn find(hwnd: HWND, query: &str, options: FindOptions, forward: bool) -> Option<(usize, usize)> {
    let state = doc_state(hwnd)?;
    if query.is_empty() {
        return None;
    }
    let wide_query = wide(query);
    let (from, to) = get_sel(state.edit);
    let start = if forward { to } else { from };
    let found = find_from(state.edit, &wide_query, start, forward, options).or_else(|| {
        let length = text_length(state.edit) as i32;
        find_from(state.edit, &wide_query, if forward { 0 } else { length }, forward, options)
    })?;
    select_match(hwnd, found);
    Some(match_position(state.edit, &wide_query, options, found.0))
}

fn select_match(hwnd: HWND, found: (i32, i32)) {
    let Some(state) = doc_state(hwnd) else { return };
    set_sel(state.edit, found.0, found.1);
    unsafe {
        SendMessageW(state.edit, EM_SCROLLCARET, None, None);
    }
    if let Some(vim) = state.vim.as_mut() {
        if vim.mode() != Mode::Insert {
            vim.clicked();
            state.caret = chars_at(&state.text, found.0);
            state.shown = (found.0, found.1);
        }
    }
    style_visible(hwnd);
}

/// Which match starts at `at`, counted from 1, and how many there are, up to a limit.
fn match_position(edit: HWND, query: &[u16], options: FindOptions, at: i32) -> (usize, usize) {
    const LIMIT: usize = 9_999;
    let (mut index, mut count, mut from) = (0, 0, 0);
    while count < LIMIT {
        let Some((start, end)) = find_from(edit, query, from, true, options) else { break };
        count += 1;
        if start == at {
            index = count;
        }
        from = end.max(start + 1);
    }
    (index, count)
}

pub fn count_matches(hwnd: HWND, query: &str, options: FindOptions) -> usize {
    let Some(state) = doc_state(hwnd) else { return 0 };
    if query.is_empty() {
        return 0;
    }
    match_position(state.edit, &wide(query), options, -1).1
}

/// Replaces the chosen match, if the selection is one, then finds the next.
pub fn replace_next(hwnd: HWND, query: &str, with: &str, options: FindOptions) -> Option<(usize, usize)> {
    let state = doc_state(hwnd)?;
    let (from, to) = get_sel(state.edit);
    let wide_query = wide(query);
    if from != to && find_from(state.edit, &wide_query, from, true, options) == Some((from, to)) {
        replace(state.edit, from, to, with);
    }
    find(hwnd, query, options, true)
}

/// Replaces every match, as one step for undo. Returns how many.
pub fn replace_all(hwnd: HWND, query: &str, with: &str, options: FindOptions) -> usize {
    let Some(state) = doc_state(hwnd) else { return 0 };
    if query.is_empty() {
        return 0;
    }
    let wide_query = wide(query);
    let with_units = units(with);
    let mut count = 0;
    let mut from = 0;
    as_one_step(state, || {
        if let Some(tom) = state.tom.as_ref() {
            unsafe {
                let _ = tom.Freeze();
            }
        }
        while let Some((start, end)) = find_from(state.edit, &wide_query, from, true, options) {
            replace(state.edit, start, end, with);
            count += 1;
            from = start + with_units;
            if count > 1_000_000 {
                break;
            }
        }
        if let Some(tom) = state.tom.as_ref() {
            unsafe {
                let _ = tom.Unfreeze();
            }
        }
    });
    count
}

/// The selected text, if it's on one line, to start a search with.
pub fn selected_word(hwnd: HWND) -> Option<String> {
    let state = doc_state(hwnd)?;
    let (from, to) = get_sel(state.edit);
    if from == to || to - from > 200 {
        return None;
    }
    let text = unsafe { state.tom.as_ref()?.Range(from, to).and_then(|r| r.GetText()).ok()?.to_string() };
    (!text.contains('\r')).then_some(text)
}

/// Moves the caret to the start of a line, counted from 1.
pub fn go_to_line(hwnd: HWND, line: usize) {
    let Some(state) = doc_state(hwnd) else { return };
    let Some(tom) = state.tom.as_ref() else { return };
    let unit = unsafe {
        let Ok(range) = tom.Range(0, 0) else { return };
        let _ = range.Move(tomParagraph.0, line.saturating_sub(1) as i32);
        range.GetStart().unwrap_or(0)
    };
    set_caret(hwnd, unit as u32);
    unsafe {
        // Puts the line a little below the top, so there's context above it.
        let display = SendMessageW(state.edit, EM_EXLINEFROMCHAR, None, Some(LPARAM(unit as isize))).0 as i32;
        let first = SendMessageW(state.edit, EM_GETFIRSTVISIBLELINE, None, None).0 as i32;
        let target = (display - state.page_lines() as i32 / 3).max(0);
        SendMessageW(state.edit, EM_LINESCROLL, Some(WPARAM(0)), Some(LPARAM((target - first) as isize)));
    }
    refresh_gutter(hwnd);
}

/// How many changes the text has had, to tell when a backup is out of date.
pub fn edits(hwnd: HWND) -> u64 {
    doc_state(hwnd).map(|state| state.edits).unwrap_or(0)
}

/// The window moved to a screen with another scale: fonts are made again at the new size.
pub fn dpi_changed(hwnd: HWND) {
    let Some(state) = doc_state(hwnd) else { return };
    let dpi = dpi(hwnd);
    unsafe {
        let _ = DeleteObject(state.status_font.into());
    }
    state.status_font = gfx::create_font(gfx::ui_face(), scale(12, dpi), 400);
    reset_fonts(state);
    state.pending.clear();
    restyle(hwnd, true);
    layout(hwnd);
}

pub fn line_total(hwnd: HWND) -> usize {
    doc_state(hwnd).map(|state| line_count(state)).unwrap_or(1)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn positions_convert_both_ways() {
        let text = "a🎉b\ncd";
        assert_eq!(units_at(text, 2), 3);
        assert_eq!(chars_at(text, 3), 2);
        assert_eq!(chars_at(text, 99), text.chars().count());
    }

    #[test]
    fn line_blocks() {
        let chars: Vec<char> = "one\ntwo\nthree".chars().collect();
        assert_eq!(line_block(&chars, 5, 5), (4, 7));
        assert_eq!(line_block(&chars, 1, 6), (0, 7));
        // A selection ending at a line's start leaves that line out.
        assert_eq!(line_block(&chars, 0, 4), (0, 3));
        assert_eq!(line_block(&chars, 13, 13), (8, 13));
    }

    #[test]
    fn changed_ranges_match_from_both_ends() {
        assert_eq!(changed_range(&[1, 2, 3], &[1, 2, 3]), (3, 3));
        assert_eq!(changed_range(&[1, 2, 3], &[1, 9, 3]), (1, 2));
        assert_eq!(changed_range(&[1, 2, 3], &[1, 2, 7, 3]), (2, 3));
        assert_eq!(changed_range(&[1, 2, 3], &[1, 3]), (1, 1));
        assert_eq!(changed_range::<i32>(&[], &[1]), (0, 1));
    }

    #[test]
    fn indentation_is_detected() {
        assert_eq!(detect_indent("a\n    b\n        c\n    d", 2, true), (4, true));
        assert_eq!(detect_indent("a\n  b\n    c\n  d", 4, true), (2, true));
        assert_eq!(detect_indent("a\n\tb\n\t\tc", 4, true), (4, false));
        assert_eq!(detect_indent("plain", 4, false), (4, false));
    }

    #[test]
    fn words_skip_markdown_punctuation() {
        assert_eq!(count_words("# Title\n- [ ] buy milk\n---"), 3);
    }

    #[test]
    fn vim_keys_from_virtual_keys() {
        assert_eq!(vim_key_for(VK_ESCAPE.0, false), Some(Key::Esc));
        assert_eq!(vim_key_for(0x52, true), Some(Key::Ctrl('r')));
        assert_eq!(vim_key_for(0x52, false), None);
        assert_eq!(vim_key_for(VK_OEM_4.0, true), Some(Key::Esc));
    }

    /// A document with a real text control in it, in a window nobody sees.
    fn open(kind: Kind, content: Content) -> (HWND, crate::saver::Saver) {
        let dir = std::env::temp_dir().join(format!("slate-doc-{}", std::process::id()));
        open_with(kind, content, &dir.join("missing"))
    }

    /// The same, with its notes in `dir`.
    fn open_with(kind: Kind, content: Content, dir: &std::path::Path) -> (HWND, crate::saver::Saver) {
        use slate_core::settings::ThemeChoice;
        unsafe {
            let _ = windows::Win32::System::Ole::OleInitialize(None);
            let parent = CreateWindowExW(WINDOW_EX_STYLE(0), w!("Static"), w!(""), WS_OVERLAPPEDWINDOW, 0, 0, 800, 600, None, None, None, None).unwrap();
            let saver = crate::saver::Saver::start(dir.join("slate.db"), dir.join("backups"), crate::util::SendHwnd::new(HWND::default()));
            let context = Context { main: parent, saver: saver.queue.clone(), theme: Theme::pick(ThemeChoice::Light), settings: Settings::default() };
            (create(parent, &context, kind, content).unwrap(), saver)
        }
    }

    const FORMATTED: &str = "# A title\n\nSome **bold**, *italic*, ~~struck~~ and `code`.\n\n- [ ] To do, **soon**\n- [x] Done\n\n> A quote with *stress*\n\n```\nlet a = 1;\n```";

    #[test]
    fn a_new_look_leaves_the_notes_formatting_alone() {
        use slate_core::settings::ThemeChoice;
        let (doc, mut saver) = open(Kind::Note { id: 1 }, Content::Note(FORMATTED));
        assert_eq!(content(doc), FORMATTED, "as opened");
        for choice in [ThemeChoice::Dark, ThemeChoice::Light] {
            set_theme(doc, Theme::pick(choice));
            assert_eq!(content(doc), FORMATTED, "after changing the theme");
        }
        let larger = Settings { note_text_size: 22, ..Settings::default() };
        apply_settings(doc, &larger);
        assert_eq!(content(doc), FORMATTED, "after changing the text size");
        dpi_changed(doc);
        assert_eq!(content(doc), FORMATTED, "after moving to another screen");
        // Nor does undo bring back the moment in between.
        unsafe {
            SendMessageW(edit_of(doc).unwrap(), EM_UNDO, None, None);
        }
        assert_eq!(content(doc), FORMATTED, "after undo");
        assert!(!is_dirty(doc), "a new look isn't an edit");
        saver.finish();
    }

    #[test]
    fn formatting_survives_a_new_look_a_save_and_reopening() {
        use slate_core::settings::ThemeChoice;
        let larger = Settings { note_text_size: 22, ..Settings::default() };
        let changes: [(&str, &dyn Fn(HWND)); 3] = [
            // Both, since one of them is what it already has.
            ("theme", &|doc| {
                set_theme(doc, Theme::pick(ThemeChoice::Dark));
                set_theme(doc, Theme::pick(ThemeChoice::Light));
            }),
            ("text size", &|doc| apply_settings(doc, &larger)),
            ("screen scale", &dpi_changed),
        ];
        for (what, change) in changes {
            let dir = std::env::temp_dir().join(format!("slate-look-{}-{}", std::process::id(), what.replace(' ', "-")));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            let store = slate_data::Store::open(&dir.join("slate.db")).unwrap();
            let id = store.create_note(FORMATTED, None).unwrap();
            let (doc, mut saver) = open_with(Kind::Note { id }, Content::Note(FORMATTED), &dir);
            change(doc);
            // An edit, so there's something to save: a letter at the end of the title.
            let edit = edit_of(doc).unwrap();
            set_sel(edit, 7, 7);
            unsafe {
                SendMessageW(edit, WM_CHAR, Some(WPARAM('s' as usize)), Some(LPARAM(1)));
            }
            assert!(is_dirty(doc), "{what}: typing is an edit");
            flush_note(doc);
            saver.catch_up(std::time::Duration::from_secs(20));
            let expected = FORMATTED.replace("A title", "A titles");
            let saved = store.note_body(id).unwrap().unwrap();
            assert_eq!(saved, expected, "{what}: as saved");
            saver.finish();
            let (again, mut saver) = open_with(Kind::Note { id }, Content::Note(&saved), &dir);
            assert_eq!(content(again), expected, "{what}: as reopened");
            saver.finish();
            drop(store);
            let _ = std::fs::remove_dir_all(&dir);
        }
    }

    #[test]
    fn undo_reaches_past_a_new_look() {
        use slate_core::settings::ThemeChoice;
        let (doc, mut saver) = open(Kind::Note { id: 1 }, Content::Note(FORMATTED));
        let edit = edit_of(doc).unwrap();
        set_sel(edit, 7, 7);
        unsafe {
            SendMessageW(edit, WM_CHAR, Some(WPARAM('s' as usize)), Some(LPARAM(1)));
        }
        restyle(doc, false);
        set_theme(doc, Theme::pick(ThemeChoice::Dark));
        unsafe {
            SendMessageW(edit, EM_UNDO, None, None);
        }
        assert_eq!(content(doc), FORMATTED);
        saver.finish();
    }

    #[test]
    fn typing_keeps_the_rest_of_the_note() {
        let (doc, mut saver) = open(Kind::Note { id: 1 }, Content::Note(FORMATTED));
        let edit = edit_of(doc).unwrap();
        // At the end of the ticked task, whose box has a typeface of its own.
        let text = read_text(edit);
        let mut at = 0;
        for line in text.split('\n') {
            at += units(line) + 1;
            if line.ends_with("Done") {
                break;
            }
        }
        set_sel(edit, at - 1, at - 1);
        for c in " it".chars() {
            unsafe {
                SendMessageW(edit, WM_CHAR, Some(WPARAM(c as usize)), Some(LPARAM(1)));
            }
            restyle(doc, false);
        }
        assert_eq!(content(doc), FORMATTED.replace("Done", "Done it"));
        saver.finish();
    }
}
