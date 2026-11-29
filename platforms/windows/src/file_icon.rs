//! The icon text files that open in Slate get in File Explorer. Setup registers Slate's file type
//! with the light page icon; the "Dark file icons" setting points it at the dark one instead.

use crate::util::wide;
use windows::Win32::System::Registry::{HKEY_CURRENT_USER, REG_SZ, RegSetKeyValueW};
use windows::Win32::UI::Shell::{SHCNE_ASSOCCHANGED, SHCNF_IDLIST, SHChangeNotify};
use windows::core::PCWSTR;

const KEY: &str = r"Software\Classes\Slate.File\DefaultIcon";
/// The icons' resource numbers in slate.exe (see res/slate.rc).
const LIGHT: u32 = 2;
const DARK: u32 = 3;

/// Points Slate's file type at the light or dark page, if Setup registered one. The exe it names
/// is kept as it is, so a portable copy running beside an installed one doesn't take it over.
pub fn apply(dark: bool) {
    let Some(current) = crate::update::read_string(KEY, "") else { return };
    let Some((exe, _)) = current.rsplit_once(',') else { return };
    let wanted = format!("{exe},-{}", if dark { DARK } else { LIGHT });
    if wanted == current {
        return;
    }
    let (key, value) = (wide(KEY), wide(&wanted));
    unsafe {
        if RegSetKeyValueW(HKEY_CURRENT_USER, PCWSTR(key.as_ptr()), PCWSTR::null(), REG_SZ.0, Some(value.as_ptr() as *const _), (value.len() * 2) as u32).is_ok() {
            // Explorer redraws file icons when told file types changed.
            SHChangeNotify(SHCNE_ASSOCCHANGED, SHCNF_IDLIST, None, None);
        }
    }
}
