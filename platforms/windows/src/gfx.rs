//! Colours, fonts and small GDI drawing helpers.

use crate::util::wide;
use windows::Win32::Foundation::{COLORREF, HWND, RECT};
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::Graphics::GdiPlus as gp;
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
/// The whole variable font, which DirectWrite (see `text.rs`) and the preview read at any weight.
pub(crate) const GEIST: &[u8] = include_bytes!("../../../assets/fonts/GeistVariable.ttf");
/// GDI can't pick a weight from a variable font: asked for 500 or 600, it smears the Regular
/// outlines wider. So three real weights are cut from `GeistVariable.ttf`, each a face of its
/// own (`fonttools varLib.instancer GeistVariable.ttf wght=500 --update-name-table --static`).
/// The interface asks for "Geist" at a weight, and `weight_face` picks the real one.
const GEIST_FACES: [(&[u8], &str); 3] = [
    (include_bytes!("../../../assets/fonts/Geist-Regular.ttf"), "Geist"),
    (include_bytes!("../../../assets/fonts/Geist-Medium.ttf"), "Geist Medium"),
    (include_bytes!("../../../assets/fonts/Geist-SemiBold.ttf"), "Geist SemiBold"),
];
const GEIST_FACE: &str = "Geist";

/// Makes Geist available to GDI in this process only: nothing is installed on the system.
fn load_geist() -> bool {
    GEIST_FACES.iter().all(|(data, _)| {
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
        ..450 => (GEIST_FACES[0].1, 400),
        450..550 => (GEIST_FACES[1].1, 500),
        _ => (GEIST_FACES[2].1, 600),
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

/// The typeface for a task's box. Geist has no ☐ or ☑, and left to itself RichEdit measured the
/// ticked one in one font and drew it from another, over the text after it. This one has both.
pub fn box_face() -> &'static str {
    static FACE: std::sync::OnceLock<&'static str> = std::sync::OnceLock::new();
    FACE.get_or_init(|| if resolves_to("Segoe UI Symbol") { "Segoe UI Symbol" } else { ui_face() })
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

/// Starts GDI+ once, for smooth shapes. False if it couldn't be.
fn gdiplus() -> bool {
    static STARTED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *STARTED.get_or_init(|| {
        let input = gp::GdiplusStartupInput { GdiplusVersion: 1, ..Default::default() };
        let mut token = 0usize;
        unsafe { gp::GdiplusStartup(&mut token, &input, std::ptr::null_mut()) == gp::Ok }
    })
}

/// A rounded rectangle as a GDI+ path. `radius` is the corner's diameter, as GDI's `RoundRect`
/// takes it, so shapes keep the size they had.
fn rounded_path(rect: &RECT, radius: i32, inset: f32) -> *mut gp::GpPath {
    let (left, top) = (rect.left as f32 + inset, rect.top as f32 + inset);
    let (width, height) = ((rect.right - rect.left) as f32 - 2.0 * inset, (rect.bottom - rect.top) as f32 - 2.0 * inset);
    let d = (radius as f32).min(width).min(height).max(0.0);
    let mut path = std::ptr::null_mut();
    unsafe {
        gp::GdipCreatePath(gp::FillModeAlternate, &mut path);
        if d <= 0.0 {
            gp::GdipAddPathRectangle(path, left, top, width, height);
        } else {
            gp::GdipAddPathArc(path, left, top, d, d, 180.0, 90.0);
            gp::GdipAddPathArc(path, left + width - d, top, d, d, 270.0, 90.0);
            gp::GdipAddPathArc(path, left + width - d, top + height - d, d, d, 0.0, 90.0);
            gp::GdipAddPathArc(path, left, top + height - d, d, d, 90.0, 90.0);
        }
        gp::GdipClosePathFigure(path);
    }
    path
}

fn smooth_graphics(dc: HDC) -> Option<*mut gp::GpGraphics> {
    if !gdiplus() {
        return None;
    }
    let mut graphics = std::ptr::null_mut();
    unsafe {
        if gp::GdipCreateFromHDC(dc, &mut graphics) != gp::Ok {
            return None;
        }
        gp::GdipSetSmoothingMode(graphics, gp::SmoothingModeAntiAlias);
        // Whole-number coordinates land on pixel edges, as they do in GDI.
        gp::GdipSetPixelOffsetMode(graphics, gp::PixelOffsetModeHalf);
    }
    Some(graphics)
}

fn argb(color: Rgb) -> u32 {
    0xFF00_0000 | (color.0 as u32) << 16 | (color.1 as u32) << 8 | color.2 as u32
}

/// A filled rounded rectangle, with smooth corners.
pub fn round_rect(dc: HDC, rect: &RECT, radius: i32, color: Rgb) {
    let Some(graphics) = smooth_graphics(dc) else {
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
        return;
    };
    unsafe {
        let path = rounded_path(rect, radius, 0.0);
        let mut brush = std::ptr::null_mut();
        gp::GdipCreateSolidFill(argb(color), &mut brush);
        gp::GdipFillPath(graphics, brush as *mut gp::GpBrush, path);
        gp::GdipDeleteBrush(brush as *mut gp::GpBrush);
        gp::GdipDeletePath(path);
        gp::GdipDeleteGraphics(graphics);
    }
}

/// A rounded rectangle's 1px outline, with smooth corners.
pub fn round_frame(dc: HDC, rect: &RECT, radius: i32, color: Rgb) {
    let Some(graphics) = smooth_graphics(dc) else {
        unsafe {
            let pen = CreatePen(PS_SOLID, 1, color.colorref());
            let old_pen = SelectObject(dc, pen.into());
            let old_brush = SelectObject(dc, GetStockObject(NULL_BRUSH));
            let _ = RoundRect(dc, rect.left, rect.top, rect.right, rect.bottom, radius, radius);
            SelectObject(dc, old_pen);
            SelectObject(dc, old_brush);
            let _ = DeleteObject(pen.into());
        }
        return;
    };
    unsafe {
        // The line's centre sits half a pixel in, so all of it is inside the rectangle.
        let path = rounded_path(rect, radius, 0.5);
        let mut pen = std::ptr::null_mut();
        gp::GdipCreatePen1(argb(color), 1.0, gp::UnitPixel, &mut pen);
        gp::GdipDrawPath(graphics, pen, path);
        gp::GdipDeletePen(pen);
        gp::GdipDeletePath(path);
        gp::GdipDeleteGraphics(graphics);
    }
}

/// Small line icons, drawn rather than taken from a font, so they're crisp and the same everywhere.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Icon {
    Close,
    Plus,
    Up,
    Down,
    More,
    /// An open book: read the page.
    Read,
    /// A tick, for a menu item that's on.
    Check,
    /// A chevron, for a menu item that opens another menu.
    Right,
    /// An arrow pointing back.
    Back,
    /// Two sliders: general settings.
    Sliders,
    /// Lines of text.
    Lines,
    /// A window.
    Window,
    /// A circled i: about.
    Info,
}

/// Draws `icon` centred in `rect`, `size` pixels square, on a 16-unit grid with round ends.
pub fn icon(dc: HDC, rect: &RECT, icon: Icon, size: i32, color: Rgb) {
    let Some(graphics) = smooth_graphics(dc) else {
        let glyph = match icon {
            Icon::Close => "\u{2715}",
            Icon::Plus => "+",
            Icon::Up => "\u{2191}",
            Icon::Down => "\u{2193}",
            Icon::More => "\u{22EF}",
            Icon::Read => "\u{25A4}",
            Icon::Check => "\u{2713}",
            Icon::Right => "\u{203A}",
            Icon::Back => "\u{2190}",
            Icon::Sliders | Icon::Lines => "\u{2261}",
            Icon::Window => "\u{25A1}",
            Icon::Info => "\u{24D8}",
        };
        text(dc, glyph, rect, color, DT_CENTER);
        return;
    };
    let unit = size as f32 / 16.0;
    let left = (rect.left + rect.right - size) as f32 / 2.0;
    let top = (rect.top + rect.bottom - size) as f32 / 2.0;
    let at = |x: f32, y: f32| gp::PointF { X: left + x * unit, Y: top + y * unit };
    unsafe {
        if icon == Icon::More {
            let mut brush = std::ptr::null_mut();
            gp::GdipCreateSolidFill(argb(color), &mut brush);
            let d = 2.4 * unit;
            for x in [3.0, 8.0, 13.0] {
                let c = at(x, 8.0);
                gp::GdipFillEllipse(graphics, brush as *mut gp::GpBrush, c.X - d / 2.0, c.Y - d / 2.0, d, d);
            }
            gp::GdipDeleteBrush(brush as *mut gp::GpBrush);
        } else {
            let lines: &[&[(f32, f32)]] = match icon {
                Icon::Close => &[&[(4.0, 4.0), (12.0, 12.0)], &[(12.0, 4.0), (4.0, 12.0)]],
                Icon::Plus => &[&[(8.0, 3.0), (8.0, 13.0)], &[(3.0, 8.0), (13.0, 8.0)]],
                Icon::Up => &[&[(4.0, 10.0), (8.0, 6.0), (12.0, 10.0)]],
                Icon::Down => &[&[(4.0, 6.0), (8.0, 10.0), (12.0, 6.0)]],
                Icon::More => &[],
                Icon::Read => &[
                    &[(8.0, 4.6), (6.4, 3.4), (2.6, 3.4), (2.6, 11.8), (6.4, 11.8), (8.0, 13.0)],
                    &[(8.0, 4.6), (9.6, 3.4), (13.4, 3.4), (13.4, 11.8), (9.6, 11.8), (8.0, 13.0)],
                    &[(8.0, 4.6), (8.0, 13.0)],
                ],
                Icon::Check => &[&[(3.5, 8.4), (6.6, 11.4), (12.5, 4.8)]],
                Icon::Right => &[&[(6.0, 3.5), (10.5, 8.0), (6.0, 12.5)]],
                Icon::Back => &[&[(8.5, 3.5), (4.0, 8.0), (8.5, 12.5)], &[(4.0, 8.0), (13.0, 8.0)]],
                // Each line stops short of its knob, which is a ring below.
                Icon::Sliders => &[&[(1.5, 5.0), (4.0, 5.0)], &[(9.0, 5.0), (14.5, 5.0)], &[(1.5, 11.0), (7.0, 11.0)], &[(12.0, 11.0), (14.5, 11.0)]],
                Icon::Lines => &[&[(2.0, 3.5), (14.0, 3.5)], &[(2.0, 8.0), (11.0, 8.0)], &[(2.0, 12.5), (7.5, 12.5)]],
                Icon::Window => &[
                    &[(3.5, 2.5), (12.5, 2.5), (14.0, 4.0), (14.0, 12.0), (12.5, 13.5), (3.5, 13.5), (2.0, 12.0), (2.0, 4.0), (3.5, 2.5)],
                    &[(2.0, 6.0), (14.0, 6.0)],
                ],
                Icon::Info => &[&[(8.0, 7.6), (8.0, 11.4)], &[(8.0, 4.8), (8.0, 4.9)]],
            };
            let rings: &[(f32, f32, f32)] = match icon {
                Icon::Sliders => &[(6.5, 5.0, 2.3), (9.5, 11.0, 2.3)],
                Icon::Info => &[(8.0, 8.0, 6.4)],
                _ => &[],
            };
            let mut pen = std::ptr::null_mut();
            gp::GdipCreatePen1(argb(color), (1.4 * unit).max(1.2), gp::UnitPixel, &mut pen);
            gp::GdipSetPenStartCap(pen, gp::LineCapRound);
            gp::GdipSetPenEndCap(pen, gp::LineCapRound);
            gp::GdipSetPenLineJoin(pen, gp::LineJoinRound);
            for line in lines {
                let points: Vec<gp::PointF> = line.iter().map(|&(x, y)| at(x, y)).collect();
                gp::GdipDrawLines(graphics, pen, points.as_ptr(), points.len() as i32);
            }
            for &(x, y, radius) in rings {
                let centre = at(x, y);
                let r = radius * unit;
                gp::GdipDrawEllipse(graphics, pen, centre.X - r, centre.Y - r, 2.0 * r, 2.0 * r);
            }
            gp::GdipDeletePen(pen);
        }
        gp::GdipDeleteGraphics(graphics);
    }
}

/// A filled rounded rectangle with a 1px edge: a standing button or field.
pub fn edged_rect(dc: HDC, rect: &RECT, radius: i32, fill: Rgb, edge: Rgb) {
    round_rect(dc, rect, radius, edge);
    let inside = RECT { left: rect.left + 1, top: rect.top + 1, right: rect.right - 1, bottom: rect.bottom - 1 };
    round_rect(dc, &inside, (radius - 2).max(0), fill);
}

/// Draws one line of text, centred down, in the font selected into `dc`: through DirectWrite
/// where it can be (see `text.rs`), otherwise GDI. Empty text draws nothing: DrawText with an
/// ellipsis reads an empty slice's address anyway.
pub fn text(dc: HDC, text: &str, rect: &RECT, color: Rgb, format: DRAW_TEXT_FORMAT) {
    if text.is_empty() {
        return;
    }
    let align = if format.0 & DT_CENTER.0 != 0 {
        crate::text::Align::Center
    } else if format.0 & DT_RIGHT.0 != 0 {
        crate::text::Align::Right
    } else {
        crate::text::Align::Left
    };
    if crate::text::draw(dc, text, rect, color, align, format.0 & DT_END_ELLIPSIS.0 != 0) {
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

/// How wide one line of text is in the font selected into `dc`, measured as `text` draws it.
pub fn text_width(dc: HDC, text: &str) -> i32 {
    if text.is_empty() {
        return 0;
    }
    if let Some(width) = crate::text::width(dc, text) {
        return width;
    }
    let mut units: Vec<u16> = text.encode_utf16().collect();
    let mut measure = RECT::default();
    unsafe {
        DrawTextW(dc, &mut units, &mut measure, DT_CALCRECT | DT_SINGLELINE | DT_NOPREFIX);
    }
    measure.right - measure.left
}

/// Text over as many lines as it takes, from the top of `rect`, broken between words.
pub fn text_wrapped(dc: HDC, text: &str, rect: &RECT, color: Rgb) {
    if text.is_empty() || crate::text::draw_wrapped(dc, text, rect, color) {
        return;
    }
    let mut units: Vec<u16> = text.encode_utf16().collect();
    let mut area = *rect;
    unsafe {
        SetTextColor(dc, color.colorref());
        SetBkMode(dc, TRANSPARENT);
        DrawTextW(dc, &mut units, &mut area, DT_WORDBREAK | DT_EDITCONTROL | DT_NOPREFIX);
    }
}

/// How tall `text` is once wrapped to `width`, as `text_wrapped` draws it.
pub fn wrapped_height(dc: HDC, text: &str, width: i32) -> i32 {
    if text.is_empty() {
        return 0;
    }
    if let Some(height) = crate::text::wrapped_height(dc, text, width) {
        return height;
    }
    let mut units: Vec<u16> = text.encode_utf16().collect();
    let mut rect = RECT { left: 0, top: 0, right: width, bottom: 0 };
    unsafe {
        DrawTextW(dc, &mut units, &mut rect, DT_CALCRECT | DT_WORDBREAK | DT_EDITCONTROL | DT_NOPREFIX);
    }
    rect.bottom - rect.top
}

thread_local! {
    /// The bitmaps `pixel_bitmap` made, which text may draw into directly.
    static PIXEL_BITMAPS: std::cell::RefCell<std::collections::HashSet<isize>> = std::cell::RefCell::new(std::collections::HashSet::new());
}

/// Whether `bitmap` is one of `pixel_bitmap`'s, laid out top-down.
pub fn is_pixel_bitmap(bitmap: HGDIOBJ) -> bool {
    PIXEL_BITMAPS.with(|set| set.borrow().contains(&(bitmap.0 as isize)))
}

/// Deletes a bitmap from `pixel_bitmap`.
pub fn free_bitmap(bitmap: HBITMAP) {
    PIXEL_BITMAPS.with(|set| set.borrow_mut().remove(&(bitmap.0 as isize)));
    unsafe {
        let _ = DeleteObject(bitmap.into());
    }
}

/// A top-down 32-bit bitmap whose pixels can be reached, so text can be smoothed into them.
/// Delete it with `free_bitmap`.
pub fn pixel_bitmap(dc: HDC, width: i32, height: i32) -> HBITMAP {
    let info = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: width.max(1),
            biHeight: -height.max(1),
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };
    let mut bits = std::ptr::null_mut();
    unsafe {
        match CreateDIBSection(Some(dc), &info, DIB_RGB_COLORS, &mut bits, None, 0) {
            Ok(bitmap) if !bitmap.is_invalid() => {
                PIXEL_BITMAPS.with(|set| set.borrow_mut().insert(bitmap.0 as isize));
                bitmap
            }
            _ => CreateCompatibleBitmap(dc, width.max(1), height.max(1)),
        }
    }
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
            let bitmap = pixel_bitmap(screen, area.right - area.left, area.bottom - area.top);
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
            free_bitmap(self.bitmap);
            let _ = DeleteDC(self.dc);
            let _ = EndPaint(self.hwnd, &self.paint);
        }
    }
}
