//! Slate's own drop-down list, in place of a Windows menu: a rounded panel with Windows 11's
//! border and shadow, an inset highlight that follows the mouse and the arrow keys, and a tick
//! beside the current choice.
//!
//! It works like a menu does. The panel never takes the focus, so the window behind it stays
//! active. It holds the mouse while it's open and runs its own message loop until something is
//! chosen or it's dismissed, reading the keys on the way through.

use crate::gfx::{self, Rgb};
use crate::theme::Theme;
use crate::util::scale;
use std::cell::RefCell;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::{DWMWA_BORDER_COLOR, DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND, DwmSetWindowAttribute};
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{PCWSTR, w};

const CLASS: PCWSTR = w!("Slate.Popup");
/// Room around the list, and each row's height, in device-independent pixels.
const PAD: i32 = 4;
const ROW: i32 = 30;
/// The narrowest the list gets.
const MIN_WIDTH: i32 = 148;

struct Open {
    items: Vec<(String, bool)>,
    hover: Option<usize>,
    theme: Theme,
    font: HFONT,
    dpi: u32,
}

thread_local! {
    static OPEN: RefCell<Option<Open>> = const { RefCell::new(None) };
}

fn colours(theme: &Theme) -> (Rgb, Rgb, Rgb) {
    // The panel sits a shade above what it opens over.
    if theme.dark {
        let back = Rgb(38, 38, 44);
        (back, back.mix(theme.text, 0.08), Rgb(64, 64, 72))
    } else {
        (theme.background, theme.selection, Rgb(214, 214, 222))
    }
}

/// Shows `items` (each a label and whether it's the current choice) under `anchor`, a rectangle
/// in `owner`'s client area, lined up with its right edge. Returns the chosen item's index.
pub fn choose(owner: HWND, anchor: RECT, items: &[(String, bool)], theme: Theme, font: HFONT, dpi: u32) -> Option<usize> {
    if items.is_empty() {
        return None;
    }
    let px = |v: i32| scale(v, dpi);
    unsafe {
        let instance = GetModuleHandleW(None).ok()?;
        let class = WNDCLASSW { lpfnWndProc: Some(popup_proc), hInstance: instance.into(), lpszClassName: CLASS, hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(), ..Default::default() };
        RegisterClassW(&class);

        // As wide as the widest label needs, and never narrower than what it opens from.
        let screen = GetDC(None);
        let previous = SelectObject(screen, font.into());
        let widest = items.iter().map(|(label, _)| gfx::text_width(screen, label)).max().unwrap_or(0);
        SelectObject(screen, previous);
        ReleaseDC(None, screen);
        let width = (widest + px(52)).max(anchor.right - anchor.left).max(px(MIN_WIDTH));
        let height = px(PAD) * 2 + px(ROW) * items.len() as i32;

        // Below the anchor, or above it if there isn't room on this screen.
        let mut corner = POINT { x: anchor.right, y: anchor.bottom };
        let _ = ClientToScreen(owner, &mut corner);
        let mut top_left = POINT { x: anchor.left, y: anchor.top };
        let _ = ClientToScreen(owner, &mut top_left);
        let mut info = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
        let _ = GetMonitorInfoW(MonitorFromPoint(corner, MONITOR_DEFAULTTONEAREST), &mut info);
        let work = info.rcWork;
        let mut y = corner.y + px(4);
        if y + height > work.bottom && top_left.y - px(4) - height >= work.top {
            y = top_left.y - px(4) - height;
        }
        let x = (corner.x - width).min(work.right - width).max(work.left);

        let current = items.iter().position(|(_, on)| *on);
        OPEN.with(|open| *open.borrow_mut() = Some(Open { items: items.to_vec(), hover: current, theme, font, dpi }));
        let Ok(hwnd) = CreateWindowExW(WS_EX_TOOLWINDOW | WS_EX_TOPMOST | WS_EX_NOACTIVATE, CLASS, w!(""), WS_POPUP, x, y, width, height, Some(owner), None, Some(instance.into()), None) else {
            OPEN.with(|open| *open.borrow_mut() = None);
            return None;
        };
        // Windows 11 rounds it and gives it a hairline border and a shadow, as its own menus have.
        let round = DWMWCP_ROUND;
        let _ = DwmSetWindowAttribute(hwnd, DWMWA_WINDOW_CORNER_PREFERENCE, &round as *const _ as *const _, 4);
        let border = colours(&theme).2.colorref();
        let _ = DwmSetWindowAttribute(hwnd, DWMWA_BORDER_COLOR, &border as *const _ as *const _, 4);
        let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
        let _ = UpdateWindow(hwnd);
        SetCapture(hwnd);

        let chosen = run(owner, hwnd, items.len());

        let _ = ReleaseCapture();
        let _ = DestroyWindow(hwnd);
        OPEN.with(|open| *open.borrow_mut() = None);
        chosen
    }
}

/// The menu loop: reads the mouse and keys until something's chosen or it's dismissed.
unsafe fn run(owner: HWND, hwnd: HWND, count: usize) -> Option<usize> {
    let row_at = |lparam: LPARAM| -> Option<usize> {
        let x = (lparam.0 & 0xFFFF) as i16 as i32;
        let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
        let mut client = RECT::default();
        unsafe {
            let _ = GetClientRect(hwnd, &mut client);
        }
        let dpi = OPEN.with(|open| open.borrow().as_ref().map_or(96, |o| o.dpi));
        let (pad, row) = (scale(PAD, dpi), scale(ROW, dpi));
        if x < 0 || x >= client.right || y < pad || y >= client.bottom - pad {
            return None;
        }
        Some((((y - pad) / row) as usize).min(count - 1))
    };
    let inside = |lparam: LPARAM| -> bool {
        let x = (lparam.0 & 0xFFFF) as i16 as i32;
        let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
        let mut client = RECT::default();
        unsafe {
            let _ = GetClientRect(hwnd, &mut client);
        }
        x >= 0 && y >= 0 && x < client.right && y < client.bottom
    };
    let root = unsafe { GetAncestor(owner, GA_ROOT) };
    // A press has to start on the list for its release to choose, so the click that opened it
    // doesn't choose too.
    let mut pressed = false;
    let mut msg = MSG::default();
    loop {
        unsafe {
            // Gone to another window or app: close, as a menu does.
            if GetCapture() != hwnd || GetForegroundWindow() != root {
                return None;
            }
            if !GetMessageW(&mut msg, None, 0, 0).as_bool() {
                PostQuitMessage(msg.wParam.0 as i32);
                return None;
            }
        }
        match msg.message {
            WM_KEYDOWN | WM_SYSKEYDOWN => {
                let hover = hovered();
                match VIRTUAL_KEY(msg.wParam.0 as u16) {
                    VK_ESCAPE | VK_TAB | VK_MENU | VK_LEFT | VK_RIGHT => return None,
                    VK_RETURN | VK_SPACE => return hover,
                    VK_UP => set_hover(hwnd, Some(hover.map_or(count - 1, |i| i.saturating_sub(1)))),
                    VK_DOWN => set_hover(hwnd, Some(hover.map_or(0, |i| (i + 1).min(count - 1)))),
                    VK_HOME | VK_PRIOR => set_hover(hwnd, Some(0)),
                    VK_END | VK_NEXT => set_hover(hwnd, Some(count - 1)),
                    _ => {}
                }
                continue;
            }
            WM_CHAR => {
                // Type-ahead: the next item starting with the letter typed.
                if let Some(typed) = char::from_u32(msg.wParam.0 as u32).map(|c| c.to_lowercase().to_string()) {
                    let start = hovered().map_or(0, |i| i + 1);
                    let next = OPEN.with(|open| {
                        let open = open.borrow();
                        let items = &open.as_ref()?.items;
                        (0..count).map(|k| (start + k) % count).find(|&i| items[i].0.to_lowercase().starts_with(&typed))
                    });
                    if next.is_some() {
                        set_hover(hwnd, next);
                    }
                }
                continue;
            }
            WM_KEYUP | WM_SYSKEYUP | WM_SYSCHAR | WM_DEADCHAR | WM_SYSDEADCHAR => continue,
            WM_MOUSEMOVE if msg.hwnd == hwnd => {
                if let Some(row) = row_at(msg.lParam) {
                    set_hover(hwnd, Some(row));
                }
                continue;
            }
            WM_LBUTTONDOWN | WM_RBUTTONDOWN | WM_MBUTTONDOWN | WM_LBUTTONDBLCLK if msg.hwnd == hwnd => {
                // A press outside closes it, and goes no further, as with a menu.
                if !inside(msg.lParam) {
                    return None;
                }
                pressed = true;
                continue;
            }
            WM_LBUTTONUP | WM_RBUTTONUP if msg.hwnd == hwnd => {
                if pressed && let Some(row) = row_at(msg.lParam) {
                    return Some(row);
                }
                pressed = false;
                continue;
            }
            WM_MBUTTONUP | WM_MOUSEWHEEL | WM_MOUSEHWHEEL => continue,
            _ => {}
        }
        unsafe {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}

fn hovered() -> Option<usize> {
    OPEN.with(|open| open.borrow().as_ref().and_then(|o| o.hover))
}

fn set_hover(hwnd: HWND, row: Option<usize>) {
    let changed = OPEN.with(|open| {
        let mut open = open.borrow_mut();
        let Some(open) = open.as_mut() else { return false };
        let changed = open.hover != row;
        open.hover = row;
        changed
    });
    if changed {
        unsafe {
            let _ = InvalidateRect(Some(hwnd), None, false);
        }
    }
}

unsafe extern "system" fn popup_proc(hwnd: HWND, message: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match message {
        WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
        WM_ERASEBKGND => LRESULT(1),
        WM_PAINT => {
            OPEN.with(|open| {
                let open = open.borrow();
                let paint = gfx::Buffered::begin(hwnd);
                let Some(open) = open.as_ref() else { return };
                paint_list(paint.dc, &paint.rect, open);
            });
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(hwnd, message, wparam, lparam) },
    }
}

fn paint_list(dc: HDC, client: &RECT, open: &Open) {
    let px = |v: i32| scale(v, open.dpi);
    let theme = &open.theme;
    let (back, hover, _) = colours(theme);
    gfx::fill(dc, client, back);
    unsafe {
        let previous = SelectObject(dc, open.font.into());
        for (index, (label, current)) in open.items.iter().enumerate() {
            let top = px(PAD) + px(ROW) * index as i32;
            let row = RECT { left: client.left + px(PAD), top, right: client.right - px(PAD), bottom: top + px(ROW) };
            if open.hover == Some(index) {
                gfx::round_rect(dc, &row, px(6), hover);
            }
            if *current {
                tick(dc, row.left + px(16), (row.top + row.bottom) / 2, open.dpi, theme.text);
            }
            gfx::text(dc, label, &RECT { left: row.left + px(32), right: row.right - px(12), ..row }, theme.text, DT_LEFT | DT_END_ELLIPSIS);
        }
        SelectObject(dc, previous);
    }
}

/// A small tick centred on (x, y), drawn with a round pen.
fn tick(dc: HDC, x: i32, y: i32, dpi: u32, color: Rgb) {
    let px = |v: i32| scale(v, dpi);
    let points = [POINT { x: x - px(5), y }, POINT { x: x - px(2), y: y + px(3) }, POINT { x: x + px(4), y: y - px(4) }];
    unsafe {
        let brush = LOGBRUSH { lbStyle: BS_SOLID, lbColor: color.colorref(), lbHatch: 0 };
        let pen = ExtCreatePen(PS_GEOMETRIC | PS_SOLID | PS_ENDCAP_ROUND | PS_JOIN_ROUND, (px(3) / 2).max(1) as u32, &brush, None);
        let previous = SelectObject(dc, pen.into());
        let _ = Polyline(dc, &points);
        SelectObject(dc, previous);
        let _ = DeleteObject(pen.into());
    }
}
