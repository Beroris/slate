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
    pub background: Rgb,
    pub text: Rgb,
    pub secondary: Rgb,
    pub tertiary: Rgb,
    /// A hovered or chosen row.
    pub selection: Rgb,
    pub divider: Rgb,
    pub accent: Rgb,
    pub on_accent: Rgb,
    pub keycap: Rgb,
    pub field: Rgb,
    pub sidebar: Rgb,
    /// The tab strip.
    pub chrome: Rgb,
    pub danger: Rgb,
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

const DARK: Theme = Theme {
    dark: true,
    background: Rgb(22, 22, 25),
    text: Rgb(236, 236, 240),
    secondary: Rgb(160, 160, 170),
    tertiary: Rgb(112, 112, 122),
    selection: Rgb(42, 42, 48),
    divider: Rgb(40, 40, 46),
    accent: Rgb(45, 212, 191),
    on_accent: Rgb(4, 47, 46),
    keycap: Rgb(46, 46, 52),
    field: Rgb(32, 32, 37),
    sidebar: Rgb(16, 16, 19),
    chrome: Rgb(16, 16, 19),
    danger: Rgb(248, 113, 113),
    warning: Rgb(251, 191, 36),
    keyword: Rgb(196, 160, 255),
    string: Rgb(152, 211, 150),
    comment: Rgb(112, 118, 132),
    number: Rgb(247, 168, 110),
    kind: Rgb(110, 196, 240),
    punct: Rgb(150, 150, 164),
    high_contrast: false,
};

const LIGHT: Theme = Theme {
    dark: false,
    background: Rgb(255, 255, 255),
    text: Rgb(28, 28, 32),
    secondary: Rgb(92, 92, 102),
    tertiary: Rgb(140, 140, 150),
    selection: Rgb(234, 240, 239),
    divider: Rgb(228, 228, 234),
    accent: Rgb(15, 118, 110),
    on_accent: Rgb(255, 255, 255),
    keycap: Rgb(234, 234, 240),
    field: Rgb(255, 255, 255),
    sidebar: Rgb(246, 246, 249),
    chrome: Rgb(246, 246, 249),
    danger: Rgb(185, 28, 28),
    warning: Rgb(161, 98, 7),
    keyword: Rgb(124, 58, 237),
    string: Rgb(21, 128, 61),
    comment: Rgb(132, 136, 148),
    number: Rgb(194, 65, 12),
    kind: Rgb(3, 105, 161),
    punct: Rgb(100, 100, 112),
    high_contrast: false,
};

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
        theme.high_contrast = is_high_contrast();
        theme
    }

    /// The colour a stretch of text takes.
    pub fn tone(&self, tone: Tone) -> Rgb {
        if self.high_contrast {
            return if matches!(tone, Tone::Link | Tone::Accent) { self.accent } else { self.text };
        }
        match tone {
            Tone::Text => self.text,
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
