//! Interface text through DirectWrite, as in Orbit. GDI puts letters on whole pixels and hints
//! them to fit, which made Geist look blocky. DirectWrite places them where the font wants them
//! and smooths them in grey, and that coverage is blended straight into the pixels of the buffer
//! being painted.
//!
//! The text being drawn takes its typeface, size and weight from the GDI font selected into the
//! DC, so callers pick fonts as before. Where DirectWrite or the buffer's pixels aren't there,
//! callers fall back to GDI. The document itself stays with RichEdit, which draws through GDI.

use crate::gfx::Rgb;
use std::cell::RefCell;
use std::collections::HashMap;
use windows::Win32::Foundation::{POINT, RECT};
use windows::Win32::Graphics::DirectWrite::*;
use windows::Win32::Graphics::Gdi::*;
use windows::core::{BOOL, IUnknown, Interface, PCWSTR, Ref, Result, implement, w};

const GEIST: PCWSTR = w!("Geist");
const LOCALE: PCWSTR = w!("en-us");

/// Where a line sits in its box, across. Lines are always centred down.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Align {
    Left,
    Center,
    Right,
}

struct Engine {
    factory: IDWriteFactory2,
    /// Geist from the bytes built into the exe, with exact weights. Windows 10 2004 and later.
    geist: Option<(IDWriteFactory6, IDWriteFontCollection2)>,
    system: IDWriteFontCollection,
    renderer: IDWriteTextRenderer,
    faces: RefCell<HashMap<(String, i32, i32), Option<Face>>>,
}

thread_local! {
    // Painting happens on the window thread only.
    static ENGINE: Option<Engine> = make_engine();
}

fn make_engine() -> Option<Engine> {
    unsafe {
        let factory: IDWriteFactory2 = DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED).ok()?;
        let mut system = None;
        factory.GetSystemFontCollection(&mut system, false).ok()?;
        let geist = factory.cast::<IDWriteFactory6>().ok().and_then(|six| Some((six.clone(), geist_fonts(&six)?)));
        Some(Engine { factory, geist, system: system?, renderer: Sink.into(), faces: RefCell::new(HashMap::new()) })
    }
}

fn with_engine<T>(f: impl FnOnce(&Engine) -> Option<T>) -> Option<T> {
    ENGINE.with(|engine| engine.as_ref().and_then(f))
}

/// Geist as a font collection of its own, read from memory: nothing is installed, and letters
/// Geist lacks still come from Windows' fallback fonts.
fn geist_fonts(factory: &IDWriteFactory6) -> Option<IDWriteFontCollection2> {
    unsafe {
        let loader = factory.CreateInMemoryFontFileLoader().ok()?;
        factory.RegisterFontFileLoader(&loader).ok()?;
        let bytes = crate::gfx::GEIST;
        let file = loader.CreateInMemoryFontFileReference(factory, bytes.as_ptr() as *const _, bytes.len() as u32, None).ok()?;
        let builder: IDWriteFontSetBuilder1 = factory.CreateFontSetBuilder().ok()?.cast().ok()?;
        builder.AddFontFile(&file).ok()?;
        let set = builder.CreateFontSet().ok()?;
        let fonts = factory.CreateFontCollectionFromFontSet(&set, DWRITE_FONT_FAMILY_MODEL_TYPOGRAPHIC).ok()?;
        has_family(&fonts.cast().ok()?, GEIST).then_some(fonts)
    }
}

fn has_family(fonts: &IDWriteFontCollection, name: PCWSTR) -> bool {
    let (mut index, mut found) = (0u32, BOOL(0));
    unsafe { fonts.FindFamilyName(name, &mut index, &mut found).is_ok() && found.as_bool() }
}

/// A typeface at a size and weight.
#[derive(Clone)]
struct Face {
    format: IDWriteTextFormat,
    ellipsis: Option<IDWriteInlineObject>,
}

/// The face of the GDI font selected into `dc`.
fn face_of(engine: &Engine, dc: HDC) -> Option<Face> {
    let mut font = LOGFONTW::default();
    unsafe {
        let handle = GetCurrentObject(dc, OBJ_FONT);
        if GetObjectW(handle, std::mem::size_of::<LOGFONTW>() as i32, Some(&mut font as *mut _ as *mut _)) == 0 {
            return None;
        }
    }
    let length = font.lfFaceName.iter().position(|&c| c == 0).unwrap_or(font.lfFaceName.len());
    let name = String::from_utf16_lossy(&font.lfFaceName[..length]);
    // Fonts here are made with a negative height: the size of the letters, which is DirectWrite's.
    let size = font.lfHeight.abs().max(1);
    let weight = if font.lfWeight == 0 { 400 } else { font.lfWeight };
    let key = (name, size, weight);
    if let Some(face) = engine.faces.borrow().get(&key) {
        return face.clone();
    }
    let face = make_face(engine, &key.0, size as f32, weight);
    engine.faces.borrow_mut().insert(key, face.clone());
    face
}

fn make_face(engine: &Engine, name: &str, px: f32, weight: i32) -> Option<Face> {
    let format: IDWriteTextFormat = match &engine.geist {
        // GDI's Geist Medium and Geist SemiBold are faces of their own (see `gfx::weight_face`): here
        // they're the one Geist, at their weight.
        Some((factory, fonts)) if name.eq_ignore_ascii_case("Geist") || name.to_ascii_lowercase().starts_with("geist ") => {
            let axes = [DWRITE_FONT_AXIS_VALUE { axisTag: DWRITE_FONT_AXIS_TAG_WEIGHT, value: weight as f32 }];
            let format: IDWriteTextFormat3 = unsafe { factory.CreateTextFormat(GEIST, fonts, &axes, px, LOCALE) }.ok()?;
            format.cast().ok()?
        }
        _ => {
            let family: Vec<u16> = name.encode_utf16().chain([0]).collect();
            let family = PCWSTR(family.as_ptr());
            if !has_family(&engine.system, family) {
                return None;
            }
            unsafe { engine.factory.CreateTextFormat(family, &engine.system, DWRITE_FONT_WEIGHT(weight), DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_STRETCH_NORMAL, px, LOCALE) }.ok()?
        }
    };
    unsafe {
        format.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP).ok()?;
        format.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER).ok()?;
    }
    let ellipsis = unsafe { engine.factory.CreateEllipsisTrimmingSign(&format) }.ok();
    Some(Face { format, ellipsis })
}

/// One line only: line breaks and tabs become spaces, one for one.
fn one_line(text: &str) -> Vec<u16> {
    text.encode_utf16().map(|unit| if unit < 0x20 || unit == 0x2028 || unit == 0x2029 { 0x20 } else { unit }).collect()
}

/// Several lines: breaks and tabs stay, other control characters become spaces.
fn many_lines(text: &str) -> Vec<u16> {
    text.encode_utf16().map(|unit| if unit < 0x20 && !matches!(unit, 0x09 | 0x0A | 0x0D) { 0x20 } else { unit }).collect()
}

fn wrapped_layout(engine: &Engine, face: &Face, units: &[u16], width: f32, height: f32) -> Option<IDWriteTextLayout> {
    let block = unsafe { engine.factory.CreateTextLayout(units, &face.format, width, height) }.ok()?;
    unsafe {
        if block.SetWordWrapping(DWRITE_WORD_WRAPPING_EMERGENCY_BREAK).is_err() {
            let _ = block.SetWordWrapping(DWRITE_WORD_WRAPPING_WRAP);
        }
        let _ = block.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_NEAR);
    }
    Some(block)
}

/// How wide one line of `text` is in the font selected into `dc`, rounded up.
pub fn width(dc: HDC, text: &str) -> Option<i32> {
    with_engine(|engine| {
        let face = face_of(engine, dc)?;
        let units = one_line(text);
        let line = unsafe { engine.factory.CreateTextLayout(&units, &face.format, 100_000.0, 1_000.0) }.ok()?;
        let mut metrics = DWRITE_TEXT_METRICS::default();
        unsafe { line.GetMetrics(&mut metrics) }.ok()?;
        Some(metrics.widthIncludingTrailingWhitespace.ceil() as i32)
    })
}

/// How tall `text` is once wrapped to `width`, rounded up.
pub fn wrapped_height(dc: HDC, text: &str, width: i32) -> Option<i32> {
    with_engine(|engine| {
        let face = face_of(engine, dc)?;
        let block = wrapped_layout(engine, &face, &many_lines(text), width.max(1) as f32, 100_000.0)?;
        let mut metrics = DWRITE_TEXT_METRICS::default();
        unsafe { block.GetMetrics(&mut metrics) }.ok()?;
        Some(metrics.height.ceil() as i32)
    })
}

/// One line in `rect`, centred down, cut short with an ellipsis if asked. False if it couldn't
/// be drawn this way, and the caller should draw it with GDI.
pub fn draw(dc: HDC, text: &str, rect: &RECT, ink: Rgb, align: Align, ellipsis: bool) -> bool {
    with_engine(|engine| {
        let canvas = Canvas::of(dc, rect)?;
        let face = face_of(engine, dc)?;
        let (width, height) = ((rect.right - rect.left).max(1) as f32, (rect.bottom - rect.top).max(1) as f32);
        let line = unsafe { engine.factory.CreateTextLayout(&one_line(text), &face.format, width, height) }.ok()?;
        unsafe {
            let _ = line.SetTextAlignment(match align {
                Align::Left => DWRITE_TEXT_ALIGNMENT_LEADING,
                Align::Center => DWRITE_TEXT_ALIGNMENT_CENTER,
                Align::Right => DWRITE_TEXT_ALIGNMENT_TRAILING,
            });
            if ellipsis && let Some(sign) = &face.ellipsis {
                let trimming = DWRITE_TRIMMING { granularity: DWRITE_TRIMMING_GRANULARITY_CHARACTER, delimiter: 0, delimiterCount: 0 };
                let _ = line.SetTrimming(&trimming, sign);
            }
        }
        render(engine, &canvas, &line, ink, rect)
    })
    .is_some()
}

/// Text over as many lines as it takes from the top of `rect`, broken between words. False if
/// it couldn't be drawn this way.
pub fn draw_wrapped(dc: HDC, text: &str, rect: &RECT, ink: Rgb) -> bool {
    with_engine(|engine| {
        let canvas = Canvas::of(dc, rect)?;
        let face = face_of(engine, dc)?;
        let (width, height) = ((rect.right - rect.left).max(1) as f32, (rect.bottom - rect.top).max(1) as f32);
        let block = wrapped_layout(engine, &face, &many_lines(text), width, height)?;
        render(engine, &canvas, &block, ink, rect)
    })
    .is_some()
}

/// The pixels behind a DC: a top-down 32-bit DIB section, with where its drawing lands.
struct Canvas {
    bits: *mut u32,
    width: i32,
    /// From the DC's drawing coordinates to the bitmap's pixels.
    offset: POINT,
    /// Where drawing may land, in pixels: the DC's clip, within the bitmap.
    clip: RECT,
}

impl Canvas {
    fn of(dc: HDC, rect: &RECT) -> Option<Canvas> {
        unsafe {
            let mut section = DIBSECTION::default();
            let bitmap = GetCurrentObject(dc, OBJ_BITMAP);
            if GetObjectW(bitmap, std::mem::size_of::<DIBSECTION>() as i32, Some(&mut section as *mut _ as *mut _)) != std::mem::size_of::<DIBSECTION>() as i32 {
                return None;
            }
            let (width, height) = (section.dsBm.bmWidth, section.dsBm.bmHeight);
            // Windows reports every DIB's height as positive, so only the ones made top-down by
            // `gfx::pixel_bitmap` are drawn into.
            if section.dsBm.bmBits.is_null() || section.dsBm.bmBitsPixel != 32 || !crate::gfx::is_pixel_bitmap(bitmap) {
                return None;
            }
            // GDI may still be holding drawing back; it has to land before the pixels are read.
            let _ = GdiFlush();
            let mut offset = POINT::default();
            let _ = GetViewportOrgEx(dc, &mut offset);
            let mut clip = RECT::default();
            GetClipBox(dc, &mut clip);
            // Only inside the text's own box, as DrawText clips.
            let clip = RECT {
                left: (clip.left.max(rect.left) + offset.x).clamp(0, width),
                top: (clip.top.max(rect.top) + offset.y).clamp(0, height),
                right: (clip.right.min(rect.right) + offset.x).clamp(0, width),
                bottom: (clip.bottom.min(rect.bottom) + offset.y).clamp(0, height),
            };
            Some(Canvas { bits: section.dsBm.bmBits as *mut u32, width, offset, clip })
        }
    }
}

/// What a draw needs on the far side of DirectWrite's callbacks.
struct Target {
    factory: IDWriteFactory2,
    bits: *mut u32,
    width: i32,
    clip: RECT,
    ink: Rgb,
    weights: [u8; 256],
    coverage: Vec<u8>,
}

fn render(engine: &Engine, canvas: &Canvas, layout: &IDWriteTextLayout, ink: Rgb, rect: &RECT) -> Option<()> {
    let clip = canvas.clip;
    if clip.left >= clip.right || clip.top >= clip.bottom {
        return Some(());
    }
    let mut target = Target { factory: engine.factory.clone(), bits: canvas.bits, width: canvas.width, clip, ink, weights: weights_for(ink), coverage: Vec::new() };
    let context = &mut target as *mut Target as *const core::ffi::c_void;
    let (x, y) = ((rect.left + canvas.offset.x) as f32, (rect.top + canvas.offset.y) as f32);
    unsafe { layout.Draw(Some(context), &engine.renderer, x, y) }.ok()
}

/// Lays one run of letters into the pixels, each by how much of it they cover.
fn blend_run(target: &mut Target, run: *const DWRITE_GLYPH_RUN, measuring: DWRITE_MEASURING_MODE, x: f32, y: f32) -> Result<()> {
    let analysis = unsafe {
        target.factory.CreateGlyphRunAnalysis(run, None, DWRITE_RENDERING_MODE_NATURAL_SYMMETRIC, measuring, DWRITE_GRID_FIT_MODE_ENABLED, DWRITE_TEXT_ANTIALIAS_MODE_GRAYSCALE, x, y)?
    };
    let bounds = unsafe { analysis.GetAlphaTextureBounds(DWRITE_TEXTURE_ALIASED_1x1)? };
    let area = RECT {
        left: bounds.left.max(target.clip.left),
        top: bounds.top.max(target.clip.top),
        right: bounds.right.min(target.clip.right),
        bottom: bounds.bottom.min(target.clip.bottom),
    };
    if area.left >= area.right || area.top >= area.bottom {
        return Ok(());
    }
    let span = (area.right - area.left) as usize;
    let rows = (area.bottom - area.top) as usize;
    target.coverage.resize(span * rows, 0);
    unsafe { analysis.CreateAlphaTexture(DWRITE_TEXTURE_ALIASED_1x1, &area, &mut target.coverage)? };
    let ink = target.ink;
    for row in 0..rows {
        let start = (area.top as usize + row) * target.width as usize + area.left as usize;
        let pixels = unsafe { std::slice::from_raw_parts_mut(target.bits.add(start), span) };
        for (pixel, &amount) in pixels.iter_mut().zip(&target.coverage[row * span..(row + 1) * span]) {
            if amount != 0 {
                *pixel = blend(*pixel, ink, target.weights[amount as usize]);
            }
        }
    }
    Ok(())
}

/// `color` laid over a pixel by `amount`. The pixel's alpha is left as it was: these buffers are
/// copied to the screen as they are.
fn blend(pixel: u32, color: Rgb, amount: u8) -> u32 {
    let amount = amount as u32;
    let mix = |below: u32, value: u8| (value as u32 * amount + below * (255 - amount) + 127) / 255;
    let r = mix((pixel >> 16) & 0xff, color.0);
    let g = mix((pixel >> 8) & 0xff, color.1);
    let b = mix(pixel & 0xff, color.2);
    (pixel & 0xff00_0000) | r << 16 | g << 8 | b
}

/// Blending straight in screen values makes light letters on dark look thin, and dark letters on
/// light look heavy. This bends the coverage to even that out, as in Orbit.
fn weights_for(ink: Rgb) -> [u8; 256] {
    let brightness = (ink.0 as f32 * 0.3 + ink.1 as f32 * 0.59 + ink.2 as f32 * 0.11) / 255.0;
    let power = 1.08 - 0.34 * brightness;
    let mut table = [0u8; 256];
    for (value, slot) in table.iter_mut().enumerate() {
        *slot = ((value as f32 / 255.0).powf(power) * 255.0 + 0.5) as u8;
    }
    table
}

#[implement(IDWriteTextRenderer)]
struct Sink;

#[allow(non_snake_case)]
impl IDWritePixelSnapping_Impl for Sink_Impl {
    fn IsPixelSnappingDisabled(&self, _context: *const core::ffi::c_void) -> Result<BOOL> {
        // Keeps each line's baseline on a whole pixel, which keeps its flat edges sharp.
        Ok(BOOL(0))
    }

    fn GetCurrentTransform(&self, _context: *const core::ffi::c_void, transform: *mut DWRITE_MATRIX) -> Result<()> {
        unsafe { *transform = DWRITE_MATRIX { m11: 1.0, m12: 0.0, m21: 0.0, m22: 1.0, dx: 0.0, dy: 0.0 } };
        Ok(())
    }

    fn GetPixelsPerDip(&self, _context: *const core::ffi::c_void) -> Result<f32> {
        // Sizes are already in pixels.
        Ok(1.0)
    }
}

#[allow(non_snake_case)]
impl IDWriteTextRenderer_Impl for Sink_Impl {
    fn DrawGlyphRun(&self, context: *const core::ffi::c_void, x: f32, y: f32, measuring: DWRITE_MEASURING_MODE, run: *const DWRITE_GLYPH_RUN, _description: *const DWRITE_GLYPH_RUN_DESCRIPTION, _effect: Ref<IUnknown>) -> Result<()> {
        let target = unsafe { &mut *(context as *mut Target) };
        blend_run(target, run, measuring, x, y)
    }

    fn DrawUnderline(&self, _context: *const core::ffi::c_void, _x: f32, _y: f32, _underline: *const DWRITE_UNDERLINE, _effect: Ref<IUnknown>) -> Result<()> {
        Ok(())
    }

    fn DrawStrikethrough(&self, _context: *const core::ffi::c_void, _x: f32, _y: f32, _strikethrough: *const DWRITE_STRIKETHROUGH, _effect: Ref<IUnknown>) -> Result<()> {
        Ok(())
    }

    /// The ellipsis arrives this way, and draws itself back through this same object.
    fn DrawInlineObject(&self, context: *const core::ffi::c_void, x: f32, y: f32, object: Ref<IDWriteInlineObject>, sideways: BOOL, right_to_left: BOOL, _effect: Ref<IUnknown>) -> Result<()> {
        let Some(object) = object.as_ref() else { return Ok(()) };
        let renderer = ENGINE.with(|engine| engine.as_ref().map(|e| e.renderer.clone()));
        let Some(renderer) = renderer else { return Ok(()) };
        unsafe { object.Draw(Some(context), &renderer, x, y, sideways.as_bool(), right_to_left.as_bool(), None) }
    }
}
