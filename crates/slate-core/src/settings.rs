//! Slate's settings and the session it brings back, kept as one small JSON file. Anything missing
//! or unreadable falls back to its default, so an old or hand-edited file never stops Slate from
//! starting.

use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ThemeChoice {
    #[default]
    System,
    Light,
    Dark,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum NoteSort {
    #[default]
    Modified,
    Created,
    Title,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub theme: ThemeChoice,
    /// Notes: Markdown marks turn into formatting as they're typed. Off shows the Markdown.
    pub format_as_you_type: bool,
    /// Vim's modes and keys, in notes and files.
    pub vim: bool,
    /// Note text, in device-independent pixels.
    pub note_text_size: u8,
    /// File text, in device-independent pixels.
    pub code_text_size: u8,
    pub word_wrap_notes: bool,
    pub word_wrap_files: bool,
    pub line_numbers: bool,
    /// The mouse wheel glides instead of jumping (when Windows' own animations are on).
    pub smooth_scrolling: bool,
    /// Look for a new version on GitHub shortly after starting and once a day.
    pub check_updates: bool,
    /// A Markdown or HTML file's preview sits beside its text, rather than in its place.
    pub preview_beside: bool,
    /// Scrolling the text scrolls its preview to the same place, and the other way round.
    pub preview_scrolls_together: bool,
    pub tab_size: u8,
    /// Tab puts in spaces rather than a tab character, in files that don't already use tabs.
    pub insert_spaces: bool,
    /// The notes sidebar beside notes (and when nothing is open).
    pub sidebar_visible: bool,
    /// The notes sidebar beside files. Off by default, so a file opens as a plain editor.
    pub sidebar_with_files: bool,
    /// The sidebar's width, in device-independent pixels.
    pub sidebar_width: u16,
    pub sort: NoteSort,
    pub session: Session,
    pub window: Option<WindowPlace>,
    /// Files opened lately, newest first.
    pub recent_files: Vec<String>,
    /// Orbit's notes were offered for import once, so the offer isn't repeated.
    pub offered_orbit_import: bool,
    /// Text files that open in Slate get a dark page icon in File Explorer, not a light one.
    pub dark_file_icons: bool,
}

impl Settings {
    pub const NOTE_SIZES: [u8; 5] = [15, 17, 19, 22, 26];
    pub const CODE_SIZES: [u8; 5] = [12, 13, 14, 16, 18];
    pub const TAB_SIZES: [u8; 3] = [2, 4, 8];
    pub const MAX_RECENT: usize = 12;

    pub fn from_json(text: &str) -> Settings {
        Settings::read(text).unwrap_or_default()
    }

    /// The settings in `text`, or nothing if it's damaged. A damaged file may be the only record
    /// of which backups belong to which tab, so whoever reads it shouldn't just carry on.
    pub fn read(text: &str) -> Option<Settings> {
        let mut settings: Settings = serde_json::from_str(text).ok()?;
        settings.note_text_size = settings.note_text_size.clamp(10, 40);
        settings.code_text_size = settings.code_text_size.clamp(9, 32);
        settings.tab_size = settings.tab_size.clamp(1, 16);
        settings.sidebar_width = settings.sidebar_width.clamp(Self::MIN_SIDEBAR, Self::MAX_SIDEBAR);
        settings.recent_files.truncate(Self::MAX_RECENT);
        Some(settings)
    }

    pub fn to_json(&self) -> String {
        serde_json::to_string_pretty(self).unwrap_or_default()
    }

    pub const MIN_SIDEBAR: u16 = 200;
    pub const MAX_SIDEBAR: u16 = 520;

    /// Puts `path` at the top of the recent files.
    pub fn remember_file(&mut self, path: &str) {
        self.recent_files.retain(|p| !p.eq_ignore_ascii_case(path));
        self.recent_files.insert(0, path.to_string());
        self.recent_files.truncate(Self::MAX_RECENT);
    }
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            theme: ThemeChoice::System,
            format_as_you_type: true,
            vim: false,
            note_text_size: 17,
            code_text_size: 14,
            word_wrap_notes: true,
            word_wrap_files: false,
            line_numbers: true,
            smooth_scrolling: true,
            check_updates: true,
            preview_beside: false,
            preview_scrolls_together: true,
            tab_size: 4,
            insert_spaces: true,
            sidebar_visible: true,
            sidebar_with_files: false,
            sidebar_width: 272,
            sort: NoteSort::Modified,
            session: Session::default(),
            window: None,
            recent_files: Vec::new(),
            offered_orbit_import: false,
            dark_file_icons: false,
        }
    }
}

/// Where the window was, so it opens there again.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WindowPlace {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
    pub maximized: bool,
}

/// When a file was last modified, since 1970, and its length. All zero for no file.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileStamp {
    pub seconds: u64,
    pub nanos: u32,
    pub length: u64,
}

/// The tabs that were open.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Session {
    pub tabs: Vec<SessionTab>,
    pub active: usize,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum SessionTab {
    Note { id: i64, #[serde(default)] caret: u32 },
    /// A file. `backup` names changes not yet saved to it, kept in the backups folder.
    /// `stamp` is the file as Slate last read or wrote it, to tell if it changed since. `unread`
    /// says some of it couldn't be read when `backup` was made.
    File { path: String, #[serde(default)] caret: u32, #[serde(default)] backup: Option<String>, #[serde(default)] stamp: Option<FileStamp>, #[serde(default)] unread: bool },
    /// A file never saved anywhere, kept in the backups folder.
    Draft { backup: String, #[serde(default)] caret: u32, #[serde(default)] title: String },
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_and_broken_files_give_defaults() {
        assert_eq!(Settings::from_json(""), Settings::default());
        assert_eq!(Settings::from_json("{not json"), Settings::default());
        let partial = Settings::from_json(r#"{"vim": true, "tab_size": 99}"#);
        assert!(partial.vim);
        assert_eq!(partial.tab_size, 16);
        assert!(partial.format_as_you_type);
    }

    #[test]
    fn a_file_cut_short_is_told_from_an_old_one() {
        let whole = Settings::default().to_json();
        assert_eq!(Settings::read(&whole), Some(Settings::default()));
        assert_eq!(Settings::read("{}"), Some(Settings::default()), "an old file without a setting is fine");
        assert_eq!(Settings::read(""), None);
        assert_eq!(Settings::read(&"\0".repeat(whole.len())), None, "what a power cut can leave");
        for cut in 1..whole.len() {
            assert_eq!(Settings::read(&whole[..cut]), None, "cut at {cut}");
        }
    }

    #[test]
    fn sessions_round_trip() {
        let mut settings = Settings::default();
        settings.session = Session { tabs: vec![SessionTab::Note { id: 4, caret: 10 }, SessionTab::File { path: r"C:\a.txt".into(), caret: 0, backup: None, stamp: Some(FileStamp { seconds: 1, nanos: 2, length: 3 }), unread: true }, SessionTab::Draft { backup: "1.txt".into(), caret: 3, title: String::new() }], active: 1 };
        assert_eq!(Settings::from_json(&settings.to_json()), settings);
    }

    #[test]
    fn recent_files_move_to_the_top_once() {
        let mut settings = Settings::default();
        settings.remember_file(r"C:\a.txt");
        settings.remember_file(r"C:\b.txt");
        settings.remember_file(r"c:\A.TXT");
        assert_eq!(settings.recent_files, vec![r"c:\A.TXT".to_string(), r"C:\b.txt".to_string()]);
    }
}
