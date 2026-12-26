//! Colours, light and dark, following Windows unless the user picks one.

use crate::gfx::Rgb;
use slate_core::markdown::Tone;
use slate_core::settings::ThemeChoice;
use windows::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_DWORD, RegGetValueW};
use windows::Win32::UI::Accessibility::{HCF_HIGHCONTRASTON, HIGHCONTRASTW};
use windows::Win32::UI::WindowsAndMessaging::{SPI_GETHIGHCONTRAST, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS, SystemParametersInfoW};
use windows::core::w;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Theme {
    pub dark: bool,
    /// The page: the document, the active tab and the find bar.
    pub background: Rgb,
    /// Interface text.
    pub text: Rgb,
    /// Text in the document, a touch softer than the interface.
    pub body_text: Rgb,
    pub secondary: Rgb,
    pub tertiary: Rgb,
    /// A chosen row.
    pub selection: Rgb,
    /// A row or quiet button under the pointer.
    pub hover: Rgb,
    pub divider: Rgb,
    /// The 1px outline of fields and standing buttons.
    pub edge: Rgb,
    /// The Windows accent, made readable on this theme.
    pub accent: Rgb,
    pub on_accent: Rgb,
    /// The accent faded into the surface, for things that are on but quiet.
    pub accent_soft: Rgb,
    /// Standing buttons and keycaps.
    pub keycap: Rgb,
    pub keycap_hover: Rgb,
    pub field: Rgb,
    /// Raised panels: dialogs.
    pub card: Rgb,
    pub sidebar: Rgb,
    /// The tab strip.
    pub chrome: Rgb,
    pub danger: Rgb,
    pub on_danger: Rgb,
    pub warning: Rgb,
    // Code colours.
    pub keyword: Rgb,
    pub string: Rgb,
    pub comment: Rgb,
    pub number: Rgb,
    pub kind: Rgb,
    pub punct: Rgb,
    pub high_contrast: bool,
}

// The Bero Suite's neutral greys, shared with Task Manager: a dark window base for the sidebar and
// tab strip, a lighter page, and hairline edges. Colour is rare: the accent marks focus, what's
// switched on, and one main button.
const DARK: Theme = Theme {
    dark: true,
    background: Rgb(0x17, 0x17, 0x17),
    text: Rgb(0xff, 0xff, 0xff),
    body_text: Rgb(0xe3, 0xe3, 0xe3),
    secondary: Rgb(0xc5, 0xc5, 0xc5),
    tertiary: Rgb(0x9a, 0x9a, 0x9a),
    selection: Rgb(0x24, 0x24, 0x24),
    hover: Rgb(0x1c, 0x1c, 0x1c),
    divider: Rgb(0x26, 0x26, 0x26),
    edge: Rgb(0x30, 0x30, 0x30),
    accent: Rgb(0x60, 0xcd, 0xff),
    on_accent: Rgb(0, 0, 0),
    accent_soft: Rgb(0x60, 0xcd, 0xff),
    keycap: Rgb(0x23, 0x23, 0x23),
    keycap_hover: Rgb(0x2a, 0x2a, 0x2a),
    field: Rgb(0x1e, 0x1e, 0x1e),
    card: Rgb(0x1c, 0x1c, 0x1c),
    sidebar: Rgb(0x10, 0x10, 0x10),
    chrome: Rgb(0x10, 0x10, 0x10),
    danger: Rgb(0xf8, 0x71, 0x71),
    on_danger: Rgb(0x1a, 0x05, 0x05),
    warning: Rgb(0xf5, 0xb0, 0x42),
    keyword: Rgb(196, 160, 255),
    string: Rgb(152, 211, 150),
    comment: Rgb(0x84, 0x84, 0x84),
    number: Rgb(247, 168, 110),
    kind: Rgb(110, 196, 240),
    punct: Rgb(0x9a, 0x9a, 0x9a),
    high_contrast: false,
};

const LIGHT: Theme = Theme {
    dark: false,
    background: Rgb(0xff, 0xff, 0xff),
    text: Rgb(0x1b, 0x1b, 0x1b),
    body_text: Rgb(0x2b, 0x2b, 0x2b),
    secondary: Rgb(0x5d, 0x5d, 0x5d),
    tertiary: Rgb(0x6e, 0x6e, 0x6e),
    selection: Rgb(0xe6, 0xe6, 0xe6),
    hover: Rgb(0xec, 0xec, 0xec),
    divider: Rgb(0xe5, 0xe5, 0xe5),
    edge: Rgb(0xdc, 0xdc, 0xdc),
    accent: Rgb(0x00, 0x5f, 0xb8),
    on_accent: Rgb(0xff, 0xff, 0xff),
    accent_soft: Rgb(0x00, 0x5f, 0xb8),
    keycap: Rgb(0xfe, 0xfe, 0xfe),
    keycap_hover: Rgb(0xf6, 0xf6, 0xf6),
    field: Rgb(0xfe, 0xfe, 0xfe),
    card: Rgb(0xff, 0xff, 0xff),
    sidebar: Rgb(0xf3, 0xf3, 0xf3),
    chrome: Rgb(0xf3, 0xf3, 0xf3),
    danger: Rgb(0xb9, 0x1c, 0x1c),
    on_danger: Rgb(0xff, 0xff, 0xff),
    warning: Rgb(0xce, 0x7a, 0x06),
    keyword: Rgb(124, 58, 237),
    string: Rgb(21, 128, 61),
    comment: Rgb(0x73, 0x73, 0x73),
    number: Rgb(194, 65, 12),
    kind: Rgb(3, 105, 161),
    punct: Rgb(0x66, 0x66, 0x66),
    high_contrast: false,
};

/// The Windows accent colour, if Windows says what it is.
fn system_accent() -> Option<Rgb> {
    let mut value = 0u32;
    let mut size = 4u32;
    let status = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            w!(r"Software\Microsoft\Windows\DWM"),
            w!("AccentColor"),
            RRF_RT_REG_DWORD,
            None,
            Some(&mut value as *mut _ as *mut _),
            Some(&mut size),
        )
    };
    // Stored as 0xAABBGGRR.
    status.is_ok().then_some(Rgb(value as u8, (value >> 8) as u8, (value >> 16) as u8))
}

fn linear(channel: u8) -> f64 {
    let c = channel as f64 / 255.0;
    if c <= 0.03928 { c / 12.92 } else { ((c + 0.055) / 1.055).powf(2.4) }
}

fn luminance(c: Rgb) -> f64 {
    0.2126 * linear(c.0) + 0.7152 * linear(c.1) + 0.0722 * linear(c.2)
}

/// WCAG contrast between two colours.
fn contrast(a: Rgb, b: Rgb) -> f64 {
    let (la, lb) = (luminance(a), luminance(b));
    let (hi, lo) = if la > lb { (la, lb) } else { (lb, la) };
    (hi + 0.05) / (lo + 0.05)
}

/// The accent moved toward white (dark) or black (light) until it stands out from the page, as in
/// Task Manager.
fn readable_accent(accent: Rgb, background: Rgb, dark: bool) -> Rgb {
    let target = if dark { Rgb(255, 255, 255) } else { Rgb(0, 0, 0) };
    let mut c = accent;
    for _ in 0..24 {
        if contrast(c, background) >= 3.6 {
            break;
        }
        c = c.mix(target, 0.08);
    }
    c
}

/// Black or white, whichever reads better on a fill.
fn ink_on(fill: Rgb) -> Rgb {
    if contrast(fill, Rgb(0, 0, 0)) >= contrast(fill, Rgb(255, 255, 255)) { Rgb(0, 0, 0) } else { Rgb(255, 255, 255) }
}

pub fn is_high_contrast() -> bool {
    let mut info = HIGHCONTRASTW { cbSize: std::mem::size_of::<HIGHCONTRASTW>() as u32, ..Default::default() };
    unsafe {
        SystemParametersInfoW(SPI_GETHIGHCONTRAST, info.cbSize, Some(&mut info as *mut _ as *mut _), SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0)).is_ok()
            && info.dwFlags.contains(HCF_HIGHCONTRASTON)
    }
}

pub fn system_uses_dark_apps() -> bool {
    let mut value = 1u32;
    let mut size = 4u32;
    let status = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            w!("Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize"),
            w!("AppsUseLightTheme"),
            RRF_RT_REG_DWORD,
            None,
            Some(&mut value as *mut _ as *mut _),
            Some(&mut size),
        )
    };
    status.is_ok() && value == 0
}

impl Theme {
    pub fn pick(choice: ThemeChoice) -> Theme {
        let dark = match choice {
            ThemeChoice::System => system_uses_dark_apps(),
            ThemeChoice::Dark => true,
            ThemeChoice::Light => false,
        };
        let mut theme = if dark { DARK } else { LIGHT };
        if let Some(accent) = system_accent() {
            theme.accent = readable_accent(accent, theme.background, dark);
            theme.on_accent = ink_on(theme.accent);
        }
        // A faint tint of the accent; fainter still if accent text on it wouldn't read, even
        // hovered. A grey accent can't get there by fading, so it's then made deeper as well.
        let target = if dark { Rgb(255, 255, 255) } else { Rgb(0, 0, 0) };
        let mut fade = if dark { 0.8 } else { 0.86 };
        for _ in 0..40 {
            theme.accent_soft = theme.accent.mix(theme.chrome, fade);
            if contrast(theme.accent, theme.accent_soft.mix(theme.accent, 0.12)) >= 4.5 {
                break;
            }
            if fade < 0.97 {
                fade += 0.03;
            } else {
                theme.accent = theme.accent.mix(target, 0.06);
            }
        }
        theme.on_accent = ink_on(theme.accent);
        theme.high_contrast = is_high_contrast();
        theme
    }

    /// The colour a stretch of text takes.
    pub fn tone(&self, tone: Tone) -> Rgb {
        if self.high_contrast {
            return if matches!(tone, Tone::Link | Tone::Accent) { self.accent } else { self.text };
        }
        match tone {
            Tone::Text => self.body_text,
            Tone::Marker => self.tertiary,
            Tone::Muted => self.secondary,
            Tone::Link | Tone::Accent => self.accent,
            Tone::Keyword => self.keyword,
            Tone::Str => self.string,
            Tone::Comment => self.comment,
            Tone::Number => self.number,
            Tone::Kind => self.kind,
            Tone::Punct => self.punct,
            Tone::Error => self.danger,
            Tone::Warning => self.warning,
        }
    }

    /// Behind code: a step from the background towards the text.
    pub fn code_back(&self) -> Rgb {
        self.background.mix(self.text, if self.dark { 0.08 } else { 0.05 })
    }
}
