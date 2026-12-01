//! Slate's own message box: painted in the app's theme and silent, unlike Windows' one, which
//! dings. A short bold title, an optional line or two under it, and buttons on a footer band.
//!
//! It's modal like `MessageBoxW`: the owner is disabled and dimmed while it's up, and the call
//! returns the button that was picked. The buttons are real (owner-drawn) push buttons, so a
//! screen reader still reads them.

use crate::gfx::{self, Buffered};
use crate::theme::Theme;
use crate::util::{key_held, scale, wide};
use std::cell::Cell;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Dwm::{DWMWA_BORDER_COLOR, DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND, DwmSetWindowAttribute};
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Controls::{DRAWITEMSTRUCT, ODS_FOCUS, ODS_SELECTED};
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{PCWSTR, w};

const CLASS: PCWSTR = w!("SlateDialog");
const SCRIM_CLASS: PCWSTR = w!("SlateScrim");
const FIRST_ID: usize = 100;
const TIMER_HOVER: usize = 1;
const TIMER_NUDGE: usize = 2;

// Sizes, in device-independent pixels.
const WIDTH: i32 = 460;
const PAD: i32 = 24;
const FOOTER: i32 = 72;
const BUTTON_H: i32 = 32;
const BUTTON_MIN: i32 = 96;
const BUTTON_GAP: i32 = 8;
/// A 6px corner, as the diameter the drawing helpers take.
const RADIUS: i32 = 12;

thread_local! {
    static THEME: Cell<Option<Theme>> = const { Cell::new(None) };
    /// The dialog that's up, if any.
    static OPEN: Cell<isize> = const { Cell::new(0) };
}

/// In OPEN while Windows' own message box is up instead.
const NATIVE: isize = -1;

/// The theme dialogs are drawn in, kept in step with the main window's.
pub fn set_theme(theme: Theme) {
    THEME.with(|t| t.set(Some(theme)));
}

fn theme() -> Theme {
    THEME.with(|t| t.get()).unwrap_or_else(|| Theme::pick(Default::default()))
}

/// One button: its label and what picking it returns.
pub struct Choice {
    pub label: &'static str,
    pub result: MESSAGEBOX_RESULT,
}

pub struct Spec<'a> {
    pub title: &'a str,
    pub body: &'a str,
    /// Left to right. The first is the main action, filled with the accent colour.
    pub choices: Vec<Choice>,
    /// Which button has the focus at first, so Enter picks it.
    pub default: usize,
    /// What Escape and closing the dialog return.
    pub escape: MESSAGEBOX_RESULT,
    /// The main action loses something, so it's red.
    pub danger: bool,
}

/// A notice with one OK button: the first paragraph of `text` is the title, the rest the body.
/// Questions go through `confirm` or `ask`, whose buttons say what they do.
pub fn tell(owner: HWND, text: &str) {
    let (title, body) = match text.split_once("\n\n") {
        Some((title, body)) => (title.trim(), body.trim()),
        None => (text.trim(), ""),
    };
    let spec = Spec { title, body, choices: vec![Choice { label: "OK", result: IDOK }], default: 0, escape: IDOK, danger: false };
    ask(owner, &spec);
}

/// A question with two answers that say what they do ("Delete", "Cancel") rather than Yes and
/// No. `danger` makes the first one red and starts the focus on the second, the safe one. True if
/// the first was picked.
pub fn confirm(owner: HWND, text: &str, yes: &'static str, no: &'static str, danger: bool) -> bool {
    let (title, body) = match text.split_once("\n\n") {
        Some((title, body)) => (title.trim(), body.trim()),
        None => (text.trim(), ""),
    };
    let spec = Spec {
        title,
        body,
        choices: vec![Choice { label: yes, result: IDYES }, Choice { label: no, result: IDNO }],
        default: if danger { 1 } else { 0 },
        escape: IDNO,
        danger,
    };
    ask(owner, &spec) == IDYES
}

struct Dialog {
    hwnd: HWND,
    theme: Theme,
    dpi: u32,
    title: Vec<u16>,
    body: Vec<u16>,
    title_font: HFONT,
    body_font: HFONT,
    button_font: HFONT,
    choices: Vec<Choice>,
    buttons: Vec<HWND>,
    escape: MESSAGEBOX_RESULT,
    default: usize,
    danger: bool,
    hover: Cell<Option<usize>>,
    /// Keys have been used, so the focused button shows a ring.
    keyboard: Cell<bool>,
    nudges: Cell<u32>,
    done: Cell<Option<MESSAGEBOX_RESULT>>,
}

impl Dialog {
    fn px(&self, value: i32) -> i32 {
        scale(value, self.dpi)
    }

    fn pick(&self, index: usize) {
        if let Some(choice) = self.choices.get(index) {
            self.done.set(Some(choice.result));
        }
    }

    fn focused(&self) -> Option<usize> {
        let focus = unsafe { GetFocus() };
        self.buttons.iter().position(|b| *b == focus)
    }

    fn focus(&self, index: usize) {
        self.keyboard.set(true);
        if let Some(&button) = self.buttons.get(index) {
            unsafe {
                let _ = SetFocus(Some(button));
            }
        }
        self.repaint_buttons();
    }

    fn repaint_buttons(&self) {
        for &button in &self.buttons {
            unsafe {
                let _ = InvalidateRect(Some(button), None, false);
            }
        }
    }

    /// Text height for `text` at `width`, wrapped.
    fn measure(&self, text: &[u16], font: HFONT, width: i32) -> i32 {
        if text.is_empty() {
            return 0;
        }
        let text = String::from_utf16_lossy(text);
        unsafe {
            let screen = GetDC(None);
            let previous = SelectObject(screen, font.into());
            let height = gfx::wrapped_height(screen, &text, width);
            SelectObject(screen, previous);
            ReleaseDC(None, screen);
            height
        }
    }

    fn label_width(&self, label: &str) -> i32 {
        unsafe {
            let screen = GetDC(None);
            let previous = SelectObject(screen, self.button_font.into());
            let width = gfx::text_width(screen, label);
            SelectObject(screen, previous);
            ReleaseDC(None, screen);
            width
        }
    }
}

impl Drop for Dialog {
    fn drop(&mut self) {
        for font in [self.title_font, self.body_font, self.button_font] {
            unsafe {
                let _ = DeleteObject(font.into());
            }
        }
    }
}

fn register() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| unsafe {
        let instance = GetModuleHandleW(None).unwrap_or_default();
        let cursor = LoadCursorW(None, IDC_ARROW).unwrap_or_default();
        RegisterClassW(&WNDCLASSW {
            lpfnWndProc: Some(dialog_proc),
            hInstance: instance.into(),
            lpszClassName: CLASS,
            hCursor: cursor,
            style: CS_DROPSHADOW,
            ..Default::default()
        });
        RegisterClassW(&WNDCLASSW {
            lpfnWndProc: Some(scrim_proc),
            hInstance: instance.into(),
            lpszClassName: SCRIM_CLASS,
            hCursor: cursor,
            hbrBackground: HBRUSH(GetStockObject(BLACK_BRUSH).0),
            ..Default::default()
        });
    });
}

/// Shows the dialog and waits for an answer.
pub fn ask(owner: HWND, spec: &Spec) -> MESSAGEBOX_RESULT {
    // One at a time: a second question while one is up (a file handed over that needs asking
    // about, say) is answered as cancelled rather than stacked on top.
    if is_open() {
        return spec.escape;
    }
    let owner = unsafe { GetAncestor(owner, GA_ROOT) };
    if theme().high_contrast {
        return native(owner, spec);
    }
    register();
    let owner_shown = !owner.is_invalid() && unsafe { IsWindowVisible(owner).as_bool() && !IsIconic(owner).as_bool() };
    let theme = theme();
    let dpi = if owner.is_invalid() { 96 } else { unsafe { GetDpiForWindow(owner) }.max(96) };
    let face = gfx::ui_face();
    let mut dialog = Box::new(Dialog {
        hwnd: HWND::default(),
        theme,
        dpi,
        title: spec.title.encode_utf16().collect(),
        body: spec.body.encode_utf16().collect(),
        title_font: gfx::create_font(face, scale(18, dpi), 600),
        body_font: gfx::create_font(face, scale(13, dpi), 400),
        button_font: gfx::create_font(face, scale(13, dpi), 500),
        choices: spec.choices.iter().map(|c| Choice { label: c.label, result: c.result }).collect(),
        buttons: Vec::new(),
        escape: spec.escape,
        default: spec.default,
        danger: spec.danger,
        hover: Cell::new(None),
        // A dialog whose safe answer isn't the first button shows which one Enter picks.
        keyboard: Cell::new(spec.default != 0),
        nudges: Cell::new(0),
        done: Cell::new(None),
    });

    // Size: wrap the text to the width, then add the footer.
    let width = dialog.px(WIDTH);
    let inner = width - 2 * dialog.px(PAD);
    let title_h = dialog.measure(&dialog.title, dialog.title_font, inner);
    let body_h = dialog.measure(&dialog.body, dialog.body_font, inner);
    let gap = if body_h > 0 { dialog.px(10) } else { 0 };
    let height = dialog.px(PAD) + title_h + gap + body_h + dialog.px(PAD) + dialog.px(FOOTER);

    // Where: centred on the owner, or on its screen if it can't be seen.
    let mut area = RECT::default();
    unsafe {
        if owner_shown {
            let _ = GetWindowRect(owner, &mut area);
        } else {
            let monitor = MonitorFromWindow(owner, MONITOR_DEFAULTTOPRIMARY);
            let mut info = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
            let _ = GetMonitorInfoW(monitor, &mut info);
            area = info.rcWork;
        }
    }
    let mut x = area.left + (area.right - area.left - width) / 2;
    let mut y = area.top + (area.bottom - area.top - height) / 2;
    // Kept on the screen, buttons and all, when the window hangs off its edge.
    unsafe {
        let monitor = MonitorFromWindow(owner, MONITOR_DEFAULTTONEAREST);
        let mut info = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
        if GetMonitorInfoW(monitor, &mut info).as_bool() {
            let work = info.rcWork;
            x = x.min(work.right - width).max(work.left);
            y = y.min(work.bottom - height).max(work.top);
        }
    }

    unsafe {
        let instance = GetModuleHandleW(None).unwrap_or_default();
        // Dims the owner's content, so the dialog reads as part of the window.
        let scrim = if owner_shown {
            let mut client = RECT::default();
            let _ = GetClientRect(owner, &mut client);
            let mut corner = POINT { x: client.left, y: client.top };
            let _ = ClientToScreen(owner, &mut corner);
            CreateWindowExW(
                WS_EX_LAYERED | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
                SCRIM_CLASS,
                PCWSTR::null(),
                WS_POPUP,
                corner.x,
                corner.y,
                client.right - client.left,
                client.bottom - client.top,
                Some(owner),
                None,
                Some(instance.into()),
                None,
            )
            .ok()
        } else {
            None
        };
        if let Some(scrim) = scrim {
            let alpha = if theme.dark { 160 } else { 96 };
            let _ = SetLayeredWindowAttributes(scrim, COLORREF(0), alpha, LWA_ALPHA);
            let _ = ShowWindow(scrim, SW_SHOWNOACTIVATE);
        }

        let title = wide(spec.title);
        let Ok(hwnd) = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            CLASS,
            PCWSTR(title.as_ptr()),
            WS_POPUP | WS_CLIPCHILDREN,
            x,
            y,
            width,
            height,
            scrim.or(Some(owner)).filter(|h| !h.is_invalid()),
            None,
            Some(instance.into()),
            None,
        ) else {
            if let Some(scrim) = scrim {
                let _ = DestroyWindow(scrim);
            }
            return spec.escape;
        };
        dialog.hwnd = hwnd;
        let corners = DWMWCP_ROUND;
        let _ = DwmSetWindowAttribute(hwnd, DWMWA_WINDOW_CORNER_PREFERENCE, &corners as *const _ as *const _, 4);
        let border = theme.divider.colorref();
        let _ = DwmSetWindowAttribute(hwnd, DWMWA_BORDER_COLOR, &border as *const _ as *const _, 4);

        // Buttons share the footer's width, as in Windows' own dialogs and Task Manager's.
        let button_h = dialog.px(BUTTON_H);
        let count = dialog.choices.len().max(1) as i32;
        let gaps = dialog.px(BUTTON_GAP) * (count - 1);
        let share = (width - 2 * dialog.px(PAD) - gaps) / count;
        let needed = dialog.choices.iter().map(|c| (dialog.label_width(c.label) + dialog.px(28)).max(dialog.px(BUTTON_MIN))).max().unwrap_or(0);
        let widths: Vec<i32> = dialog.choices.iter().map(|_| share.max(needed)).collect();
        let total: i32 = widths.iter().sum::<i32>() + gaps;
        let mut left = width - dialog.px(PAD) - total;
        let top = height - dialog.px(FOOTER) + (dialog.px(FOOTER) - button_h) / 2;
        for (index, choice) in dialog.choices.iter().enumerate() {
            let label = wide(choice.label);
            let button = CreateWindowExW(
                WINDOW_EX_STYLE(0),
                w!("BUTTON"),
                PCWSTR(label.as_ptr()),
                WS_CHILD | WS_VISIBLE | WS_TABSTOP | WINDOW_STYLE(BS_OWNERDRAW as u32),
                left,
                top,
                widths[index],
                button_h,
                Some(hwnd),
                Some(HMENU((FIRST_ID + index) as *mut _)),
                Some(instance.into()),
                None,
            )
            .unwrap_or_default();
            dialog.buttons.push(button);
            left += widths[index] + dialog.px(BUTTON_GAP);
        }

        let pointer = &*dialog as *const Dialog;
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, pointer as isize);
        OPEN.with(|o| o.set(hwnd.0 as isize));
        if !owner.is_invalid() {
            let _ = EnableWindow(owner, false);
        }
        let _ = ShowWindow(hwnd, SW_SHOW);
        let _ = SetForegroundWindow(hwnd);
        if let Some(&button) = dialog.buttons.get(spec.default) {
            let _ = SetFocus(Some(button));
        }

        let mut msg = MSG::default();
        let result = loop {
            if let Some(result) = (*pointer).done.get() {
                break result;
            }
            let got = GetMessageW(&mut msg, None, 0, 0);
            if !got.as_bool() {
                // Quitting: hand the quit on to the main loop.
                PostQuitMessage(msg.wParam.0 as i32);
                break spec.escape;
            }
            if handle_key(&*pointer, &msg) {
                continue;
            }
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        };

        // Give the owner back first, so it's the one that gets activated.
        if !owner.is_invalid() {
            let _ = EnableWindow(owner, true);
        }
        OPEN.with(|o| o.set(0));
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
        let _ = DestroyWindow(hwnd);
        if let Some(scrim) = scrim {
            let _ = DestroyWindow(scrim);
        }
        result
    }
}

/// Whether one of these dialogs is up.
pub fn is_open() -> bool {
    OPEN.with(|o| o.get()) != 0
}

/// Answers the open dialog as if it was cancelled, so its caller can finish.
pub fn dismiss() {
    let open = OPEN.with(|o| o.get());
    if open == NATIVE {
        // Windows' own box: close it as cancelled.
        unsafe extern "system" fn close(hwnd: HWND, _: LPARAM) -> windows::core::BOOL {
            let mut class = [0u16; 16];
            let length = unsafe { GetClassNameW(hwnd, &mut class) } as usize;
            if String::from_utf16_lossy(&class[..length]) == "#32770" {
                let _ = unsafe { EndDialog(hwnd, IDCANCEL.0 as isize) };
            }
            true.into()
        }
        unsafe {
            let _ = EnumThreadWindows(windows::Win32::System::Threading::GetCurrentThreadId(), Some(close), LPARAM(0));
        }
        return;
    }
    if let Some(dialog) = (open != 0).then_some(HWND(open as *mut _)).and_then(dialog_of) {
        dialog.done.set(Some(dialog.escape));
        unsafe {
            // Wakes the dialog's message loop to see it.
            let _ = PostMessageW(Some(dialog.hwnd), WM_NULL, WPARAM(0), LPARAM(0));
        }
    }
}

/// With High Contrast on, Windows' own message box, which draws in the system's colours. The
/// buttons then read Yes, No and Cancel, in the same order as ours.
fn native(owner: HWND, spec: &Spec) -> MESSAGEBOX_RESULT {
    let text = if spec.body.is_empty() { spec.title.to_string() } else { format!("{}\n\n{}", spec.title, spec.body) };
    let has = |result: MESSAGEBOX_RESULT| spec.choices.iter().any(|c| c.result == result);
    // Two answers become OK and Cancel, so Escape still works; Yes and No whose Escape is a third
    // answer of its own keep a Cancel for it.
    let escapes_apart = !spec.choices.iter().any(|c| c.result == spec.escape);
    let kind = match spec.choices.len() {
        3 if has(IDYES) && has(IDNO) && has(IDCANCEL) => MB_YESNOCANCEL,
        2 if escapes_apart && has(IDYES) && has(IDNO) => MB_YESNOCANCEL,
        2 => MB_OKCANCEL,
        _ => MB_OK,
    };
    let default = match spec.default {
        1 => MB_DEFBUTTON2,
        2 => MB_DEFBUTTON3,
        _ => MB_DEFBUTTON1,
    };
    // No icon: an icon brings Windows' sound with it.
    let icon = MESSAGEBOX_STYLE(0);
    let text = wide(&text);
    // Marked open, so quitting waits for it like one of ours.
    OPEN.with(|o| o.set(NATIVE));
    let answer = unsafe { MessageBoxW(Some(owner).filter(|h| !h.is_invalid()), PCWSTR(text.as_ptr()), w!("Slate"), kind | default | icon) };
    OPEN.with(|o| o.set(0));
    match (kind, answer) {
        (MB_OKCANCEL, IDOK) => spec.choices[0].result,
        (MB_OKCANCEL, _) => spec.choices[1].result,
        _ if spec.choices.iter().any(|c| c.result == answer) => answer,
        _ => spec.escape,
    }
}

/// Keys for the dialog, read before they're dispatched. Returns true if one was used.
fn handle_key(dialog: &Dialog, msg: &MSG) -> bool {
    let ours = msg.hwnd == dialog.hwnd || dialog.buttons.contains(&msg.hwnd);
    if !ours {
        return false;
    }
    match msg.message {
        // Nothing types here, and Windows dings at a letter it can't place.
        WM_CHAR | WM_SYSCHAR => return true,
        WM_KEYDOWN | WM_SYSKEYDOWN => {}
        _ => return false,
    }
    let key = VIRTUAL_KEY(msg.wParam.0 as u16);
    let count = dialog.buttons.len();
    let current = dialog.focused().unwrap_or(dialog.default);
    match key {
        VK_ESCAPE => dialog.done.set(Some(dialog.escape)),
        VK_RETURN | VK_SPACE => dialog.pick(current),
        VK_TAB => {
            let next = if key_held(VK_SHIFT) { (current + count - 1) % count } else { (current + 1) % count };
            dialog.focus(next);
        }
        VK_LEFT | VK_UP => dialog.focus(current.saturating_sub(1)),
        VK_RIGHT | VK_DOWN => dialog.focus((current + 1).min(count - 1)),
        VK_F4 if msg.message == WM_SYSKEYDOWN => dialog.done.set(Some(dialog.escape)),
        _ => {
            // A button's first letter picks it, with or without Alt.
            if !matches!(key.0, 0x30..=0x39 | 0x41..=0x5A) || key_held(VK_CONTROL) {
                return msg.message == WM_SYSKEYDOWN;
            }
            if let Some(index) = dialog.choices.iter().position(|c| c.label.as_bytes().first().is_some_and(|b| b.eq_ignore_ascii_case(&(key.0 as u8)))) {
                // The red button takes Alt with its letter, so a key typed a moment too late
                // can't throw anything away.
                if !(dialog.danger && index == 0) || msg.lParam.0 & (1 << 29) != 0 {
                    dialog.pick(index);
                }
            }
        }
    }
    true
}

/// Called by the owner for `WM_SETCURSOR`: a click on it while a dialog is up nudges the dialog,
/// rather than letting Windows ding. Returns true if it did.
pub fn nudge_on_blocked_click(lparam: LPARAM) -> bool {
    let hit = (lparam.0 & 0xFFFF) as i16 as i32;
    let mouse = ((lparam.0 >> 16) & 0xFFFF) as u32;
    if hit != HTERROR || !matches!(mouse, WM_LBUTTONDOWN | WM_RBUTTONDOWN | WM_MBUTTONDOWN) {
        return false;
    }
    nudge()
}

fn nudge() -> bool {
    let open = OPEN.with(|o| o.get());
    if open == 0 || open == NATIVE {
        return false;
    }
    let hwnd = HWND(open as *mut _);
    unsafe {
        let _ = SetForegroundWindow(hwnd);
        if let Some(dialog) = dialog_of(hwnd) {
            dialog.nudges.set(4);
            set_border(dialog, true);
            let _ = SetTimer(Some(hwnd), TIMER_NUDGE, 90, None);
        }
    }
    true
}

fn set_border(dialog: &Dialog, accent: bool) {
    let color = if accent { dialog.theme.accent } else { dialog.theme.divider }.colorref();
    unsafe {
        let _ = DwmSetWindowAttribute(dialog.hwnd, DWMWA_BORDER_COLOR, &color as *const _ as *const _, 4);
    }
}

fn dialog_of(hwnd: HWND) -> Option<&'static Dialog> {
    let pointer = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *const Dialog;
    unsafe { pointer.as_ref() }
}

fn paint(dialog: &Dialog) {
    let buffer = Buffered::begin(dialog.hwnd);
    let dc = buffer.dc;
    let theme = &dialog.theme;
    let rect = buffer.rect;
    let footer_top = rect.bottom - dialog.px(FOOTER);
    gfx::fill(dc, &RECT { bottom: footer_top, ..rect }, theme.card);
    gfx::fill(dc, &RECT { top: footer_top, ..rect }, theme.sidebar);
    gfx::fill(dc, &RECT { top: footer_top, bottom: footer_top + 1, ..rect }, theme.divider);
    let pad = dialog.px(PAD);
    let inner = rect.right - 2 * pad;
    let title_h = dialog.measure(&dialog.title, dialog.title_font, inner);
    unsafe {
        let previous = SelectObject(dc, dialog.title_font.into());
        let area = RECT { left: pad, top: pad, right: pad + inner, bottom: pad + title_h };
        gfx::text_wrapped(dc, &String::from_utf16_lossy(&dialog.title), &area, theme.text);
        if !dialog.body.is_empty() {
            SelectObject(dc, dialog.body_font.into());
            let top = pad + title_h + dialog.px(10);
            let area = RECT { left: pad, top, right: pad + inner, bottom: footer_top - pad };
            gfx::text_wrapped(dc, &String::from_utf16_lossy(&dialog.body), &area, theme.secondary);
        }
        SelectObject(dc, previous);
    }
}

fn draw_button(dialog: &Dialog, item: &DRAWITEMSTRUCT) {
    let index = item.CtlID as usize - FIRST_ID;
    let Some(choice) = dialog.choices.get(index) else { return };
    let theme = &dialog.theme;
    let pressed = item.itemState.0 & ODS_SELECTED.0 != 0;
    let focused = item.itemState.0 & ODS_FOCUS.0 != 0;
    let hovered = dialog.hover.get() == Some(index);
    let main = index == 0 && dialog.choices.len() > 1 || dialog.choices.len() == 1;
    // The main action is filled (accent, or red when it loses something); the rest are standing
    // buttons with a hairline edge. Filled ones fade a little under the pointer, as in Task Manager.
    let (fill, ink) = match (main, dialog.danger) {
        (true, true) => (theme.danger, theme.on_danger),
        (true, false) => (theme.accent, theme.on_accent),
        _ => (theme.keycap, theme.text),
    };
    let fill = match (main, pressed, hovered) {
        (true, true, _) => fill.mix(theme.sidebar, 0.2),
        (true, false, true) => fill.mix(theme.sidebar, 0.1),
        (false, true, _) => theme.keycap.mix(theme.sidebar, 0.5),
        (false, false, true) => theme.keycap_hover,
        _ => fill,
    };
    let rect = item.rcItem;
    let dc = item.hDC;
    // Paint off screen, so hovering doesn't flicker.
    unsafe {
        let width = rect.right - rect.left;
        let height = rect.bottom - rect.top;
        let memory = CreateCompatibleDC(Some(dc));
        let bitmap = gfx::pixel_bitmap(dc, width, height);
        let old_bitmap = SelectObject(memory, bitmap.into());
        let local = RECT { left: 0, top: 0, right: width, bottom: height };
        gfx::fill(memory, &local, theme.sidebar);
        let radius = dialog.px(RADIUS);
        if main {
            gfx::round_rect(memory, &local, radius, fill);
        } else {
            gfx::edged_rect(memory, &local, radius, fill, theme.edge);
        }
        if focused && dialog.keyboard.get() {
            // The keyboard focus: a 2px ring, only once keys are in use. Accent, or the text
            // colour on the accent-filled button, where accent wouldn't show.
            let ring = dialog.px(2);
            gfx::round_rect(memory, &local, radius, if main { theme.text } else { theme.accent });
            let inside = RECT { left: ring, top: ring, right: width - ring, bottom: height - ring };
            gfx::round_rect(memory, &inside, (radius - ring).max(0), fill);
        }
        let old_font = SelectObject(memory, dialog.button_font.into());
        gfx::text(memory, choice.label, &local, ink, DT_CENTER);
        SelectObject(memory, old_font);
        let _ = BitBlt(dc, rect.left, rect.top, width, height, Some(memory), 0, 0, SRCCOPY);
        SelectObject(memory, old_bitmap);
        gfx::free_bitmap(bitmap);
        let _ = DeleteDC(memory);
    }
}

unsafe extern "system" fn dialog_proc(hwnd: HWND, message: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    unsafe {
        let Some(dialog) = dialog_of(hwnd) else { return DefWindowProcW(hwnd, message, wparam, lparam) };
        match message {
            WM_PAINT => {
                paint(dialog);
                LRESULT(0)
            }
            WM_ERASEBKGND => LRESULT(1),
            WM_DRAWITEM => {
                if let Some(item) = (lparam.0 as *const DRAWITEMSTRUCT).as_ref() {
                    draw_button(dialog, item);
                }
                LRESULT(1)
            }
            WM_COMMAND => {
                let id = wparam.0 & 0xFFFF;
                if (wparam.0 >> 16) as u32 == BN_CLICKED && id >= FIRST_ID {
                    dialog.pick(id - FIRST_ID);
                }
                LRESULT(0)
            }
            WM_SETCURSOR => {
                // Hover, from which child the pointer is over.
                let over = HWND(wparam.0 as *mut _);
                let hover = dialog.buttons.iter().position(|b| *b == over);
                if hover != dialog.hover.get() {
                    dialog.hover.set(hover);
                    dialog.repaint_buttons();
                    if hover.is_some() {
                        let _ = SetTimer(Some(hwnd), TIMER_HOVER, 60, None);
                    }
                }
                DefWindowProcW(hwnd, message, wparam, lparam)
            }
            WM_TIMER if wparam.0 == TIMER_HOVER => {
                // The pointer can leave a button straight out of the window: check it's still there.
                let mut point = POINT::default();
                let _ = GetCursorPos(&mut point);
                let under = WindowFromPoint(point);
                if dialog.hover.get().and_then(|i| dialog.buttons.get(i)).is_none_or(|b| *b != under) {
                    dialog.hover.set(None);
                    dialog.repaint_buttons();
                    let _ = KillTimer(Some(hwnd), TIMER_HOVER);
                }
                LRESULT(0)
            }
            WM_TIMER if wparam.0 == TIMER_NUDGE => {
                dialog.nudges.set(dialog.nudges.get().saturating_sub(1));
                set_border(dialog, dialog.nudges.get() % 2 == 1);
                if dialog.nudges.get() == 0 {
                    let _ = KillTimer(Some(hwnd), TIMER_NUDGE);
                }
                LRESULT(0)
            }
            WM_CLOSE => {
                dialog.done.set(Some(dialog.escape));
                LRESULT(0)
            }
            WM_ACTIVATE => {
                // Coming back to the dialog: put the focus back on a button.
                if (wparam.0 & 0xFFFF) as u32 != WA_INACTIVE
                    && dialog.focused().is_none()
                    && let Some(&button) = dialog.buttons.get(dialog.default)
                {
                    let _ = SetFocus(Some(button));
                }
                LRESULT(0)
            }
            _ => DefWindowProcW(hwnd, message, wparam, lparam),
        }
    }
}

unsafe extern "system" fn scrim_proc(hwnd: HWND, message: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    unsafe {
        match message {
            WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
            WM_LBUTTONDOWN | WM_RBUTTONDOWN | WM_MBUTTONDOWN => {
                nudge();
                LRESULT(0)
            }
            _ => DefWindowProcW(hwnd, message, wparam, lparam),
        }
    }
}
