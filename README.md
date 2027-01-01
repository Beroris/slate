<img src="assets/icon.svg" width="64" height="64" alt="">

# Slate

A fast, lightweight notes app and text editor. Part of the Bero Lightweight Suite.

Notes that format themselves as you type and save themselves while you're typing. Plain-text and
code files open in the same window, in colour, and are saved in the encoding and with the line
endings they came with. It starts in under a tenth of a second on a fast PC with nothing open (a
long note takes longer) and idles at about 20 MB.

## What it does

**Notes**
- Type `# `, `**bold**`, `*italic*`, `- `, `1. ` or `- [ ] ` and it becomes formatting. The marks
  disappear, and the note is still saved as Markdown underneath.
- Saves itself as you type, so there's nothing to lose.
- Folders, pinning, a trash that empties itself after 30 days, and sorting by last changed,
  created or title.
- Instant full-text search (Ctrl+P), with the arrow keys and Enter to open.

**Files**
- Text, Markdown, JSON, XML, YAML, INI, TOML, CSV, logs and source code in over 20 languages.
- Line numbers, word wrap, find and replace, go to line, and moving or duplicating lines.
- Reads UTF-8, UTF-16 and Windows-1252. Keeps CRLF or LF as the file had it (the most common one,
  if it mixes them), and lets you change either from the status bar.
- Opens as a plain editor: the notes sidebar steps aside while a file is in front (Ctrl+\ brings
  it back, and Slate remembers which you prefer).
- Notices when another program changes a file.
- Shows a Markdown or HTML file as it looks rendered (Ctrl+Shift+V, or the book button beside
  the menu), in place of the text or beside it. It keeps up as you type, and the two scroll
  together (Settings or the View menu turns that off). A preview runs no scripts. A web page can't
  use the internet either, unless you allow both for that file. Markdown can show pictures from
  the web.
- Asks before saving over a file it couldn't read all of.
- Comfortable with big files: a 20 MB log opens in about a second.

**Everywhere**
- Tabs, drag and drop, and the session coming back as you left it, unsaved changes included.
  Closing Slate never asks you anything.
- Dark and light themes, following Windows by default.
- Smooth scrolling with the mouse wheel. It follows Windows' "Animation effects" setting, and
  Settings turns it off.
- A distraction-free mode (F11), and Vim keys if you want them.
- A proper settings page (Ctrl+,): four pages of options, each saying what it does, and
  applied the moment you change it.
- Its own file icons in File Explorer: a page with Slate's lines on it, light or dark.
- Updates itself from GitHub: an "Update" button appears when a new version is downloaded and
  checked. It can also start when you sign in (off unless you turn it on).
- Copies your Orbit notes in, if you have any. Orbit isn't touched.

## Install

Get the latest release from [Releases](https://github.com/Beroris/slate/releases/latest):

- `Slate-<version>-Setup.exe` installs Slate for you alone, with no admin prompt. It puts Slate in
  "Open with" for text, Markdown, config, data and code files (about 90 types), lists it in
  Settings → Default apps, and can add "Open with Slate" to every file's right-click menu. It
  never takes a file type over: pick Slate as the default for the ones you want.
- `Slate-<version>-Portable.exe` runs from anywhere and keeps its notes and settings in a
  `Slate settings` folder beside itself.

Either one keeps itself up to date.

### Building it yourself

`scripts\package-windows.ps1` builds both files into `dist\`. It needs [Rust](https://rustup.rs)
and Inno Setup 6 (`winget install JRSoftware.InnoSetup`). For just the app, `cargo build --release`
makes `target\release\slate.exe`.

## Shortcuts

| Keys | |
| --- | --- |
| Ctrl+N / Ctrl+Shift+N | New note / new file |
| Ctrl+O | Open a file |
| Ctrl+S / Ctrl+Shift+S | Save / save as (or export a note) |
| Ctrl+W | Close the tab |
| Ctrl+Shift+T | Reopen the last closed tab |
| Ctrl+Tab, Ctrl+PgUp/PgDn | Switch tabs |
| Ctrl+P | Search notes |
| Ctrl+F / Ctrl+H | Find / replace |
| F3 / Shift+F3 | Next / previous match |
| Ctrl+G | Go to line |
| Ctrl+B, Ctrl+I, Ctrl+E | Bold, italic, code |
| Ctrl+1 to Ctrl+6 | Heading |
| Ctrl+Enter | Tick a task |
| Ctrl+/ | Comment lines |
| Alt+Up / Alt+Down | Move lines |
| Ctrl+D / Ctrl+Shift+K | Duplicate / delete lines |
| Alt+Z | Word wrap |
| Ctrl+\ | Sidebar |
| F11 | Distraction-free |
| Ctrl+Shift+V | Preview a Markdown or HTML file |
| Ctrl+Plus / Ctrl+Minus / Ctrl+0 | Zoom |
| Ctrl+, | Settings |

Everything else is in the ⋯ menu at the top right.

## How it's built

Rust, Win32, GDI, DirectWrite and Windows' own RichEdit control, with no runtime to install. The
preview is the one place a web view is used: it borrows the WebView2 that Windows 11 ships with,
only while a preview is open. Notes live in SQLite. See [docs/architecture.md](docs/architecture.md).

## License

GPL-3.0. Geist is used under the SIL Open Font License (`assets/fonts/Geist-LICENSE.txt`).
