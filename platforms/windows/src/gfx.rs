//! Colours, fonts and small GDI drawing helpers.

use crate::util::wide;
use windows::Win32::Foundation::{COLORREF, HWND, RECT};
use windows::Win32::Graphics::Gdi::*;
use windows::core::PCWSTR;

#[derive(Clone, Copy, PartialEq, Eq, Debug, Hash)]
pub struct Rgb(pub u8, pub u8, pub u8);

impl Rgb {
    pub const fn colorref(self) -> COLORREF {
        COLORREF(self.0 as u32 | (self.1 as u32) << 8 | (self.2 as u32) << 16)
    }

    /// This colour moved a fraction of the way towards another.
    pub fn mix(self, other: Rgb, amount: f32) -> Rgb {
        let channel = |a: u8, b: u8| (a as f32 + (b as f32 - a as f32) * amount).round() as u8;
        Rgb(channel(self.0, other.0), channel(self.1, other.1), channel(self.2, other.2))
    }
}

pub fn create_font(face: &str, height_px: i32, weight: i32) -> HFONT {
    let (face, weight) = weight_face(face, weight);
    let name = wide(face);
    unsafe {
        CreateFontW(
            -height_px,
            0,
            0,
            0,
            weight,
            0,
            0,
            0,
            DEFAULT_CHARSET,
            OUT_TT_PRECIS,
            CLIP_DEFAULT_PRECIS,
            CLEARTYPE_QUALITY,
            (DEFAULT_PITCH.0 | FF_DONTCARE.0) as u32,
            PCWSTR(name.as_ptr()),
        )
    }
}

/// Geist, the interface typeface, built into the exe and scaled up 3% so it sits as large as
/// Inter. See `assets/fonts/Geist-LICENSE.txt`.
///
/// GDI can't pick a weight from a variable font: asked for 500 or 600, it smears the Regular
/// outlines wider. So three real weights are cut from `GeistVariable.ttf`, each a face of its
/// own (`fonttools varLib.instancer GeistVariable.ttf wght=500 --update-name-table --static`).
/// The interface asks for "Geist" at a weight, and `weight_face` picks the real one.
const GEIST: [(&[u8], &str); 3] = [
    (include_bytes!("../../../assets/fonts/Geist-Regular.ttf"), "Geist"),
    (include_bytes!("../../../assets/fonts/Geist-Medium.ttf"), "Geist Medium"),
    (include_bytes!("../../../assets/fonts/Geist-SemiBold.ttf"), "Geist SemiBold"),
];
const GEIST_FACE: &str = "Geist";

/// Makes Geist available to GDI in this process only: nothing is installed on the system.
fn load_geist() -> bool {
    GEIST.iter().all(|(data, _)| {
        let mut count = 0u32;
        let handle = unsafe { AddFontMemResourceEx(data.as_ptr() as *const _, data.len() as u32, None, &mut count) };
        !handle.is_invalid() && count > 0
    })
}

/// The face and weight to ask GDI for. Geist's heavier weights are faces of their own, asked for
/// at their own weight so GDI doesn't embolden them again; 700 and up get SemiBold too.
fn weight_face(face: &str, weight: i32) -> (&str, i32) {
    if face != GEIST_FACE {
        return (face, weight);
    }
    match weight {
        ..450 => (GEIST[0].1, 400),
        450..550 => (GEIST[1].1, 500),
        _ => (GEIST[2].1, 600),
    }
}

/// Whether GDI really gives `name` when asked for it, rather than a stand-in.
pub fn resolves_to(name: &str) -> bool {
    let font = create_font(name, 12, FW_NORMAL.0 as i32);
    let found = unsafe {
        let screen = GetDC(None);
        let dc = CreateCompatibleDC(Some(screen));
        ReleaseDC(None, screen);
        let previous = SelectObject(dc, font.into());
        let mut face = [0u16; 64];
        let length = GetTextFaceW(dc, Some(&mut face));
        SelectObject(dc, previous);
        let _ = DeleteDC(dc);
        String::from_utf16_lossy(&face[..(length.max(1) - 1) as usize]).eq_ignore_ascii_case(name)
    };
    unsafe {
        let _ = DeleteObject(font.into());
    }
    found
}

/// The interface and note typeface: Geist, or Windows' own if Geist couldn't be loaded.
pub fn ui_face() -> &'static str {
    static FACE: std::sync::OnceLock<&'static str> = std::sync::OnceLock::new();
    FACE.get_or_init(|| {
        if load_geist() && resolves_to(GEIST_FACE) {
            GEIST_FACE
        } else if resolves_to("Segoe UI Variable Text") {
            "Segoe UI Variable Text"
        } else {
            "Segoe UI"
        }
    })
}

/// The fixed-width typeface for files and code.
pub fn mono_face() -> &'static str {
    static FACE: std::sync::OnceLock<&'static str> = std::sync::OnceLock::new();
    FACE.get_or_init(|| if resolves_to("Cascadia Mono") { "Cascadia Mono" } else { "Consolas" })
}

pub fn fill(dc: HDC, rect: &RECT, color: Rgb) {
    unsafe {
        let brush = CreateSolidBrush(color.colorref());
        FillRect(dc, rect, brush);
        let _ = DeleteObject(brush.into());
    }
}

/// A smooth filled circle on a known plain background. GDI's own circles have stepped edges,
/// which show at this size, so each pixel is blended by how much of it the circle covers.
pub fn dot(dc: HDC, center_x: f32, center_y: f32, diameter: f32, color: Rgb, back: Rgb) {
    let radius = diameter / 2.0;
    let left = (center_x - radius).floor() as i32;
    let top = (center_y - radius).floor() as i32;
    let right = (center_x + radius).ceil() as i32;
    let bottom = (center_y + radius).ceil() as i32;
    for y in top..bottom {
        for x in left..right {
            // 4 × 4 samples per pixel.
            let mut inside = 0;
            for sy in 0..4 {
                for sx in 0..4 {
                    let dx = x as f32 + (sx as f32 + 0.5) / 4.0 - center_x;
                    let dy = y as f32 + (sy as f32 + 0.5) / 4.0 - center_y;
                    if dx * dx + dy * dy <= radius * radius {
                        inside += 1;
                    }
                }
            }
            if inside > 0 {
                unsafe {
                    let _ = SetPixelV(dc, x, y, back.mix(color, inside as f32 / 16.0).colorref());
                }
            }
        }
    }
}

pub fn round_rect(dc: HDC, rect: &RECT, radius: i32, color: Rgb) {
    unsafe {
        let brush = CreateSolidBrush(color.colorref());
        let pen = CreatePen(PS_SOLID, 1, color.colorref());
        let old_brush = SelectObject(dc, brush.into());
        let old_pen = SelectObject(dc, pen.into());
        let _ = RoundRect(dc, rect.left, rect.top, rect.right, rect.bottom, radius, radius);
        SelectObject(dc, old_brush);
        SelectObject(dc, old_pen);
        let _ = DeleteObject(brush.into());
        let _ = DeleteObject(pen.into());
    }
}

/// Draws one line of text. Empty text draws nothing: DrawText with an ellipsis reads an empty
/// slice's address anyway.
pub fn text(dc: HDC, text: &str, rect: &RECT, color: Rgb, format: DRAW_TEXT_FORMAT) {
    if text.is_empty() {
        return;
    }
    let mut units: Vec<u16> = text.encode_utf16().collect();
    let mut area = *rect;
    unsafe {
        SetTextColor(dc, color.colorref());
        SetBkMode(dc, TRANSPARENT);
        DrawTextW(dc, &mut units, &mut area, format | DT_SINGLELINE | DT_VCENTER | DT_NOPREFIX);
    }
}

pub fn text_width(dc: HDC, text: &str) -> i32 {
    if text.is_empty() {
        return 0;
    }
    let mut units: Vec<u16> = text.encode_utf16().collect();
    let mut measure = RECT::default();
    unsafe {
        DrawTextW(dc, &mut units, &mut measure, DT_CALCRECT | DT_SINGLELINE | DT_NOPREFIX);
    }
    measure.right - measure.left
}

/// Paints into an off-screen bitmap and copies it on at the end, so nothing flickers.
pub struct Buffered {
    hwnd: HWND,
    paint: PAINTSTRUCT,
    screen: HDC,
    pub dc: HDC,
    bitmap: HBITMAP,
    previous: HGDIOBJ,
    pub rect: RECT,
}

impl Buffered {
    pub fn begin(hwnd: HWND) -> Buffered {
        unsafe {
            let mut paint = PAINTSTRUCT::default();
            let screen = BeginPaint(hwnd, &mut paint);
            let mut rect = RECT::default();
            let _ = windows::Win32::UI::WindowsAndMessaging::GetClientRect(hwnd, &mut rect);
            let dc = CreateCompatibleDC(Some(screen));
            // Only as big as what needs painting, shifted so drawing still uses window
            // coordinates. Painting a strip of a big window then costs a strip, not the window.
            let area = paint.rcPaint;
            let bitmap = CreateCompatibleBitmap(screen, (area.right - area.left).max(1), (area.bottom - area.top).max(1));
            let previous = SelectObject(dc, bitmap.into());
            let _ = SetViewportOrgEx(dc, -area.left, -area.top, None);
            Buffered { hwnd, paint, screen, dc, bitmap, previous, rect }
        }
    }
}

impl Drop for Buffered {
    fn drop(&mut self) {
        unsafe {
            let area = self.paint.rcPaint;
            let _ = BitBlt(self.screen, area.left, area.top, area.right - area.left, area.bottom - area.top, Some(self.dc), area.left, area.top, SRCCOPY);
            SelectObject(self.dc, self.previous);
            let _ = DeleteObject(self.bitmap.into());
            let _ = DeleteDC(self.dc);
            let _ = EndPaint(self.hwnd, &self.paint);
        }
    }
}
