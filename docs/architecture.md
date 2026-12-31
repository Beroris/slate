# How Slate is built

Slate is a notes app and a plain-text editor in one window. It's Win32, GDI, DirectWrite and the
RichEdit control that ships with Windows, in one Rust process with no runtime beside it. This page
is for whoever works on it next.

## Where it came from

Slate grew out of Orbit's Notes (`orbit/platforms/windows/src/note.rs` and `orbit-data`). The parts
that worked well came over:

- **Formatting as you type.** Typing `**bold**`, `# `, `- `, `1. ` or `- [ ] ` turns the marks into
  formatting, with no Markdown showing, and the note is written back as Markdown. Each paragraph's
  kind (heading, quote or code) is kept as its RichEdit paragraph style, and bold, italic and the
  others are real formatting. Only lines that changed are restyled, with undo suspended so styling
  never becomes an undo step.
- **Vim keys**, which work on a copy of the text and hand back requests (undo, save, scroll).
- **The Markdown helpers**: list continuation, task toggling and link detection.
- **The SQLite notes store**, with FTS5, WAL and a migration that backs the database up before
  upgrading it.

Orbit itself wasn't changed. Slate copied `markdown.rs`, `rich_text.rs` and `vim_text.rs` into
`slate-core`, and has its own database, settings and window. Orbit's notes can be copied in
once, read-only (see "Importing from Orbit").

## Layout

```
crates/slate-core    No Windows calls: Markdown, rich text, Vim, syntax colours, text files, previews, settings
crates/slate-data    The notes library (SQLite)
platforms/windows    The app: windows, painting, files, the message loop
```

macOS and Linux would add a `platforms/<os>` beside Windows. The two crates and their tests stay as
they are. The Windows layer is the only part that knows about RichEdit or GDI.

### slate-core

| Module | What it does |
| --- | --- |
| `markdown` | Colours raw Markdown (for `.md` files and notes with formatting off), plus list, task and link editing helpers. Its `Tone`s also name the code colours. |
| `rich_text` | The formatted note model: lines with a block kind and styled spans, to and from Markdown, plus what typing a mark or Enter should do. |
| `vim_text` | Vim's modes, motions, operators, registers, counts, `.` and macros, on a plain buffer. |
| `syntax` | A small hand-written scanner per language family (C-like, Python, shell, SQL, JSON, YAML, INI and TOML, XML and HTML, CSS, CSV, logs). It has no regex or grammar files, and lines over 4,000 characters stay plain. |
| `text_file` | Reads bytes as text and writes it back: BOM sniffing, UTF-16 without a BOM, valid UTF-8, then Windows-1252. It remembers the encoding and line endings, flags mixed endings, binary-looking content and lossy reads, and refuses to write a character the encoding can't hold. It also picks the characters that stand in for the few RichEdit can't hold, such as NULs. |
| `preview` | Turns a Markdown file into the page its preview shows, each block marked with the line of text it came from, and holds the policy that keeps that page from running anything. |
| `settings` | One JSON file. Anything missing falls back to its default. A damaged file is copied to `settings.damaged.json`, and every backup opens as a draft, since nothing says whose they are any more. It also holds the session (open tabs, with hot-exit backups). |

### slate-data

One database, `slate.db`:

- `notes`: body (Markdown), title, preview, created and updated times, pinned, folder, trashed time,
  and source (for imports).
- `folders`.
- `notes_fts`: kept up to date by triggers.

Search is FTS5, ranked by bm25. Lists without a search put pinned notes first, then sort by last
changed, created or title. Trashed notes are removed after 30 days. A save is one `UPDATE` that does
nothing when the body hasn't changed.

### The Windows app

| File | What it does |
| --- | --- |
| `main.rs` | Single instance: a named mutex, with `WM_COPYDATA` passing files to the running copy. `--quit` asks the running copy to save and close (for the installer). It also runs the message loop. DLLs are only loaded from Windows' own folder (`build.rs` sets the same for the ones it's linked to), so one left beside a portable copy is never run. |
| `app/page.rs` | The settings page, painted in place of the window's contents while it's open: a rail of four pages (General, Editor, Windows, About) like the suite's other apps, and plain rows split by hairlines. |
| `app.rs` | The main window. It paints the sidebar, tab strip, find bar and empty state into one buffer. Its child windows are only the text fields and the documents. It handles menus, shortcuts, the session, hot exit and changes on disk. |
| `doc.rs` | One tab: a child window holding a RichEdit, a line-number gutter and a status bar. It's either a note or a file. |
| `saver.rs` | Saves notes on their own thread, with their own SQLite connection, so typing never waits on the disk. Several queued saves of one note collapse to the newest. A save that fails is tried again every 3 seconds. |
| `update.rs` | New versions from GitHub releases: a daily look, a checked download, and Setup's update mode or a swapped portable exe (see "Updating"). |
| `menu.rs` | Slate's own menus, submenus and drop-down lists: rounded panels that never take the focus, hold the mouse and run their own message loop until something's chosen. |
| `dialog.rs` | Slate's own questions and messages, in place of Windows' message boxes, and silent. |
| `preview.rs` | A Markdown or HTML file as it looks rendered, in a WebView2 that exists only while a preview is open (see "Previews"). |
| `text.rs` | Draws the interface's text with DirectWrite, with Geist read from memory at any weight. GDI is the fallback. |
| `file_icon.rs` | Which page icon (light or dark) text files get in File Explorer: the "Dark file icons" setting rewrites the file type's DefaultIcon. |
| `startup.rs` | "Start Slate when I sign in": the Run-key value the installer's option writes too. |
| `files.rs` | Safe writes (a temp file beside the target, flushed to the disk, then `ReplaceFileW`; if the target ends up damaged, the temp file stays and the error names it), the open and save dialogs, and dropped files. |
| `gfx.rs`, `theme.rs` | Fonts (Geist built in, privately loaded), colours, smooth shapes and icons through GDI+, and double-buffered painting. |

## Decisions

**Notes and files stay apart.** A note lives in the database and saves itself 400 ms after typing
stops. A file lives on disk and is written only on Ctrl+S. Nothing turns one into the other.
"Save as" on a note exports a copy to a `.md` file, and the note stays a note.

**One RichEdit per tab.** Each tab keeps its own undo history, caret and scroll position, and
closing a tab gives its memory back. Hidden tabs cost only their text.

**RichEdit, not a custom editor.** RichEdit brings IME, accessibility, bidirectional text,
spell-check underlines and decent large-file handling, and it's already in Windows. TOM
(`ITextDocument`) does the styling and paragraph work.

**Colouring big files lazily.** Lines are coloured where they're on screen (plus a margin) at once,
and the rest in the background, at most 6 ms at a time so typing and scrolling never wait long. After an edit, only lines whose text changed are
recoloured. Past 256 KB, recolouring waits for a 150 ms pause in typing. Past 4 MB, files aren't
coloured at all.

**Never asking on close.** Closing the window or signing out saves every note and backs up every
unsaved file to `backups\`, then reopens them next time with the changes still unsaved. A backup is
also written every 15 seconds while there are unsaved changes, so a crash loses little. Only closing
a single tab with unsaved changes asks.

A note whose save fails is tried again every 3 seconds, even after its tab has closed. Until that
works, its text is also in `backups\note-<id>-<n>.txt`. If neither place can take it, Slate asks
before closing. Slate never sweeps that folder: at the next start, a note's file there becomes a
note of its own, and any other backup the session doesn't mention opens as a draft.

**Changes on disk.** When Slate is switched back to, a tab is chosen or a file is saved, the file's modified time and
size are checked. A tab with no unsaved changes reloads quietly. One with changes asks, defaulting
to keeping yours. A file that's been deleted stays open, marked unsaved.

**The control holds the formatting.** A formatted note is saved from what its text control shows, so
anything that resets the look of all the text (theme, text size, screen scale) must go through
`keeping_formatting`, or bold, italic and code are lost from the note itself.

**Saving keeps what was there.** Saving keeps the file's encoding, BOM and line endings, which can be
changed from the status bar. If Windows-1252 can't hold a character, Slate offers UTF-8 instead.
Files that look binary ask before opening.

**Smooth scrolling at the monitor's rate.** A turn of the wheel sets where the view is headed, and
it glides there, easing out. Frames come from a thread that waits on `DwmFlush`, which returns once
per refresh (300 times a second on a 300 Hz screen), and posts one frame at a time to the document.
Windows' timers can't do this: they tick at most 64 times a second. Each frame moves by the time
that really passed, so the speed is the same at any refresh rate. A frame costs about 2 ms: the
line numbers are placed with two questions to RichEdit, not one per line, and paint buffers only
cover the area being painted. While a glide runs, background colouring and RichEdit's own
background layout (up to 0.1 s a tick in a big file) wait. It follows Windows' Animation effects
setting.

**A settings page, not a settings window.** Ctrl+, (or Settings in the ⋯ menu) puts the settings
page in place of the window's contents, as Windows 11's own apps do, and Esc goes back. A rail
holds its four pages, as in Orbit's settings. Each setting is a row with a line saying what it does,
and changes apply and save at once, so there's no OK button. The theme is a segmented switch, the
other choices open a list (`menu.rs`), and it all works from the keyboard (Tab and the arrow keys,
Space and Enter, Ctrl+Tab for the next page). The ⋯ menu keeps the actions and quick switches
(preview, sidebar, distraction-free, wrap, line numbers, sort). The encoding, line-ending, language
and indentation items in the status bar each open a small menu.

**Its own menus and messages.** Every menu, list and question is drawn by Slate (`menu.rs`,
`dialog.rs`), so they match the window in both themes and make no sound. A menu works as Windows'
do: arrow keys, Enter, Esc, a letter to jump, and a click outside to close. In High Contrast, Slate
steps aside and Windows' own menus are used. Slate's menus aren't announced by screen readers yet.

**Previews.** Ctrl+Shift+V shows a Markdown or HTML file as it looks rendered, in place of the text
or beside it, in the WebView2 that Windows 11 ships with. It's made when a preview opens and closed
with the last one, so Slate without a preview is as light as before. The page comes from a made-up
address that Slate answers itself, and is brought up to date once typing pauses. A Markdown page
can't run anything: a content security policy allows only its text, styles, pictures and Slate's
own font. It can show pictures from the web, and files from this PC or the shared folder it was
opened from, but never makes Windows contact another computer for one.

A web page (HTML or SVG) starts with no scripts, no internet, no frames and no forms: a policy sent
with everything it loads says so, and its browser is told that no address leads anywhere. It gets
styles, pictures and fonts from its own folder. If it looks like it wants more, a strip above it
offers "Allow for this file", which is also in the View menu and lasts until the tab closes. An
allowed page still can't fetch files to read, and pages it frames from its folder are kept apart
from it. Its pictures, styles and scripts from there do load, so a script that knows a picture's
name could read that. It stops when it's off the screen, and a link to another page opens that one
in a tab of its own, which isn't allowed anything yet. Markdown, web pages and allowed web pages
each get a browser of their own, a web page's is a private one that keeps nothing, and no preview
can download a file or ask for the camera. The text and its
preview scroll together (a setting): Markdown by the line each block came from, HTML by how far
through the page it is. The browser runs without its graphics process and with its network
service folded in, which about halves its memory, to roughly 80 MB while a preview is open.

## Data

- `%APPDATA%\Slate\`: `settings.json`, `slate.db`, and `backups\`.
- A copy whose file name contains "portable" keeps all of that in `Slate settings\` beside itself.
- `SLATE_DATA_DIR` overrides the folder, and `SLATE_TRACE=1` writes timings to `trace.log` in it.

## Importing from Orbit

On first run, if `%LOCALAPPDATA%\Orbit\orbit.db` exists, Slate offers once to copy Orbit's notes into
a folder named Orbit. Orbit's database is opened read-only and never written. Each copied note
remembers its Orbit id, so importing again (from the menu) skips notes already brought over. The
two apps don't sync.

## Measured

These are release builds on the development PC (Windows 11), measured with `SLATE_TRACE` and the
process's working set about 1.5–6 s after launch.

| What | Result |
| --- | --- |
| Start to ready, nothing open | 78 ms (window shown about 60 ms into setup) |
| Memory, nothing open or a few small tabs | 20–24 MB working set, about 4 MB private |
| Open a 20 KB Rust file | 34 ms |
| Open a 2 MB Rust file (coloured lazily) | 185 ms, 48 MB working set |
| Open a 20 MB log (not coloured) | 1.1 s, 75 MB working set |
| `slate.exe`, release | 3.0 MB (SQLite and Geist included) |

1.2.0 against 1.2.1-trial.1, in the Windows 11 test VM on 2026-12-24. Other VMs were busy, so read
these as rough. Where there are two figures, they are two rounds of the same test. "1.2.0" is its code
with the timing points added.

| What | 1.2.0 | 1.2.1-trial.1 |
| --- | --- | --- |
| Restyle after a key in a 3000-line note, median | 22.1, 22.8 ms | 4.0, 2.8 ms |
| The same, slowest key | 31.3, 42.9 ms | 5.1, 4.3 ms |
| Processor time per key in that note | 26.8, 29.2 ms | 7.7, 5.4 ms |
| Start to ready with a short note, median of 12 | 203 ms | 203 ms |
| Start to ready with that long note, median of 12 | 826 ms | 842 ms |
| Search 2000 notes, per letter | 72, 72 ms | 94, 80 ms |
| Open a 2 MB Rust file | 1082, 921 ms | 426, 401 ms |
| Open a 20 MB log | 3.1, 2.2 s | 2.2, 2.3 s |
| Settings file writes in 45 s, left alone | 3 | 1 |
| `slate.exe`, release | 4.07 MB | 4.30 MB |

The starts alternated between the two versions, so the 16 ms on the long note is within the noise. An
earlier run, disturbed by a memory test on the same PC, had the 2 MB file at 535 and 375 ms before
and 428 and 659 ms after, so that gain is not certain. The same run had search at 93 and 84 ms before
and 76 and 96 ms after, so search is no faster and may be slightly slower.

Not measured yet: typing latency in files over 2 MB, files over 100 MB, and long sessions.

## Known gaps

- Find is plain text (no regular expressions) and searches the current tab only.

## Installing

`installer/slate.iss` (Inno Setup, built by `scripts/package-windows.ps1`) follows Prism's: per
user, into `%LOCALAPPDATA%\Programs\Slate`, closing Slate with `--quit` first and waiting on the
`Local\Slate.Running` mutex every copy holds. It registers a `Slate.File` type and adds it to each
text extension's `OpenWithProgids`, to `Applications\slate.exe\SupportedTypes`, and to
`Software\Slate\Capabilities` (Default apps). It never writes a type's default, which Windows
reserves for the user. Uninstalling removes only Slate's own values, and asks before deleting
notes and settings, defaulting to keeping them. The extension list lives in the script's `[Code]`.
"Start Slate when I sign in" is off unless ticked; it writes `"…\slate.exe" --minimized` to the
Run key, the same value the settings page's switch writes, so the two agree.

## Updating

It follows Prism's updater. About 10 seconds after starting, and then once a day (Settings turns it
off), Slate asks GitHub's API for the latest release of `Beroris/slate`, and nothing else. A
newer one downloads in the background, only from github.com, and is checked against the size and
SHA-256 GitHub lists. Then an "Update" button appears beside the ⋯ menu:

- The installed copy runs the new Setup with `/VERYSILENT /UPDATE` and closes. Setup's update mode
  keeps every choice as it was, and starts Slate again with `--updated`.
- The portable copy renames itself to `….old`, moves the new exe in under the same name, starts it
  with `--after-update <pid>` (which waits for the old one to go and deletes it), and closes.
- A build from source only links to the release page.

Closing is the usual close, so notes are saved and unsaved files backed up, and the new version
opens with every tab as it was. A test build can set `SLATE_TEST_VERSION` and `SLATE_TEST_FEED`
(a local copy of GitHub's answer) to try the whole path without publishing.
