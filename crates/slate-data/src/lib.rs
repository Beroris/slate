//! Slate's notes library: one SQLite database with full-text search.
//!
//! Notes are saved as Markdown. The first line that reads as text is the title, so "type and go"
//! is all a quick note needs. Queries return small summaries with bounded previews, and SQLite's
//! page cache is capped, so memory doesn't grow with the number or size of notes.

use rusqlite::{Connection, OpenFlags, OptionalExtension, params};
use slate_core::markdown::plain_line;
use slate_core::settings::NoteSort;
use std::path::Path;

pub type Result<T> = std::result::Result<T, rusqlite::Error>;

const MIGRATIONS: &[&str] = &[r#"
    CREATE TABLE folders (
        id INTEGER PRIMARY KEY,
        name TEXT NOT NULL,
        created_at INTEGER NOT NULL
    );
    CREATE TABLE notes (
        id INTEGER PRIMARY KEY,
        title TEXT NOT NULL,
        body TEXT NOT NULL,
        created_at INTEGER NOT NULL,
        updated_at INTEGER NOT NULL,
        pinned INTEGER NOT NULL DEFAULT 0,
        folder_id INTEGER REFERENCES folders(id) ON DELETE SET NULL,
        deleted_at INTEGER,
        -- Where an imported note came from, such as `orbit:12`, so importing twice adds nothing.
        source TEXT
    );
    CREATE INDEX notes_recent ON notes(deleted_at, pinned DESC, updated_at DESC, id DESC);
    CREATE INDEX notes_folder ON notes(folder_id);
    CREATE UNIQUE INDEX notes_source ON notes(source) WHERE source IS NOT NULL;
    CREATE VIRTUAL TABLE notes_fts USING fts5(
        title, body, content='notes', content_rowid='id',
        tokenize='unicode61 remove_diacritics 2'
    );
    CREATE TRIGGER notes_ai AFTER INSERT ON notes BEGIN
        INSERT INTO notes_fts(rowid, title, body) VALUES (new.id, new.title, new.body);
    END;
    CREATE TRIGGER notes_ad AFTER DELETE ON notes BEGIN
        INSERT INTO notes_fts(notes_fts, rowid, title, body) VALUES ('delete', old.id, old.title, old.body);
    END;
    CREATE TRIGGER notes_au AFTER UPDATE OF title, body ON notes BEGIN
        INSERT INTO notes_fts(notes_fts, rowid, title, body) VALUES ('delete', old.id, old.title, old.body);
        INSERT INTO notes_fts(rowid, title, body) VALUES (new.id, new.title, new.body);
    END;
"#];

fn tune(conn: &Connection, on_disk: bool) -> Result<()> {
    // A 1 MiB page cache and no memory mapping, so memory doesn't scale with the database.
    conn.execute_batch("PRAGMA cache_size = -1024; PRAGMA mmap_size = 0; PRAGMA temp_store = MEMORY; PRAGMA foreign_keys = ON;")?;
    conn.busy_timeout(std::time::Duration::from_secs(3))?;
    if on_disk {
        conn.execute_batch("PRAGMA journal_mode = WAL; PRAGMA synchronous = NORMAL; PRAGMA wal_autocheckpoint = 256; PRAGMA journal_size_limit = 1048576;")?;
    }
    Ok(())
}

/// Applies each migration once, tracked in `user_version`. Existing data is copied first.
fn migrate(conn: &mut Connection) -> Result<()> {
    let current: u32 = conn.query_row("PRAGMA user_version", [], |r| r.get(0))?;
    if current as usize > MIGRATIONS.len() {
        // Written by a newer Slate. Leave it alone rather than guess at its shape.
        return Err(rusqlite::Error::InvalidQuery);
    }
    if current > 0 && (current as usize) < MIGRATIONS.len() {
        if let Some(path) = conn.path().filter(|path| !path.is_empty()).map(String::from) {
            let backup = format!("{path}.before-v{}.bak", MIGRATIONS.len());
            let _ = std::fs::remove_file(&backup);
            conn.execute("VACUUM INTO ?1", [&backup])?;
        }
    }
    for (index, step) in MIGRATIONS.iter().enumerate().skip(current as usize) {
        let tx = conn.transaction()?;
        tx.execute_batch(step)?;
        tx.execute_batch(&format!("PRAGMA user_version = {}", index + 1))?;
        tx.commit()?;
    }
    Ok(())
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NoteSummary {
    pub id: i64,
    pub title: String,
    pub preview: String,
    pub created_at: i64,
    pub updated_at: i64,
    pub pinned: bool,
    pub folder_id: Option<i64>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Folder {
    pub id: i64,
    pub name: String,
    pub count: i64,
}

/// Which notes a list shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Scope {
    All,
    Pinned,
    Folder(i64),
    /// Notes in no folder.
    Unfiled,
    Trash,
}

const PREVIEW_CHARS: usize = 90;
const TITLE_CHARS: usize = 120;
/// Days a trashed note stays before it's removed for good.
pub const TRASH_DAYS: u32 = 30;

/// The lines of a note as they read, without Markdown's marks, leaving out lines that are only
/// marks, such as a rule.
fn plain_lines(body: &str) -> impl Iterator<Item = String> + '_ {
    body.lines().map(plain_line).filter(|line| !line.trim().is_empty())
}

pub fn title_from_body(body: &str) -> String {
    match plain_lines(body).next() {
        Some(first) => make_preview(&first, TITLE_CHARS),
        None => String::new(),
    }
}

fn after_title(body: &str) -> String {
    let rest: Vec<String> = plain_lines(body).skip(1).take(12).collect();
    make_preview(&rest.join(" "), PREVIEW_CHARS)
}

/// A single-line preview, cut on a character boundary.
pub fn make_preview(text: &str, max_chars: usize) -> String {
    let mut out = String::with_capacity(max_chars.min(text.len()) + 1);
    let mut count = 0;
    let mut last_was_space = true;
    for c in text.chars() {
        if count == max_chars {
            out.push('…');
            break;
        }
        let c = if c.is_whitespace() || c.is_control() { ' ' } else { c };
        if c == ' ' && last_was_space {
            continue;
        }
        last_was_space = c == ' ';
        out.push(c);
        count += 1;
    }
    let trimmed = out.trim_end().len();
    out.truncate(trimmed);
    out
}

/// A safe FTS5 prefix query: every token is quoted, so operators and stray punctuation in what's
/// typed can't cause an error or change the query's meaning.
fn fts_query(input: &str) -> Option<String> {
    let mut out = String::new();
    for token in input.split(|c: char| !c.is_alphanumeric()) {
        if token.is_empty() {
            continue;
        }
        if !out.is_empty() {
            out.push(' ');
        }
        out.push('"');
        out.push_str(token);
        out.push_str("\"*");
    }
    if out.is_empty() { None } else { Some(out) }
}

pub fn now_unix() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0)
}

fn summary(row: &rusqlite::Row<'_>) -> rusqlite::Result<NoteSummary> {
    let head: String = row.get(2)?;
    Ok(NoteSummary {
        id: row.get(0)?,
        title: row.get(1)?,
        preview: after_title(&head),
        created_at: row.get(3)?,
        updated_at: row.get(4)?,
        pinned: row.get::<_, i64>(5)? != 0,
        folder_id: row.get(6)?,
    })
}

// Only the head of the body is read for a preview, however long the note is.
const SUMMARY_COLUMNS: &str = "n.id, n.title, substr(n.body, 1, 2048), n.created_at, n.updated_at, n.pinned, n.folder_id";

pub struct Store {
    conn: Connection,
}

/// How an import went.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Imported {
    pub added: usize,
    /// Already imported before.
    pub skipped: usize,
}

impl Store {
    pub fn open(path: &Path) -> Result<Store> {
        let mut conn = Connection::open(path)?;
        tune(&conn, true)?;
        migrate(&mut conn)?;
        Ok(Store { conn })
    }

    pub fn open_in_memory() -> Result<Store> {
        let mut conn = Connection::open_in_memory()?;
        tune(&conn, false)?;
        migrate(&mut conn)?;
        Ok(Store { conn })
    }

    // --- Notes ---

    pub fn create_note(&self, body: &str, folder: Option<i64>) -> Result<i64> {
        let now = now_unix();
        self.conn
            .prepare_cached("INSERT INTO notes(title, body, created_at, updated_at, folder_id) VALUES (?1, ?2, ?3, ?3, ?4)")?
            .execute(params![title_from_body(body), body, now, folder])?;
        Ok(self.conn.last_insert_rowid())
    }

    /// Has every change on this connection reach the disk before it counts as saved. Without it, a
    /// power cut can take back the last few seconds.
    pub fn flush_every_save(&self) -> Result<()> {
        self.conn.execute_batch("PRAGMA synchronous = FULL;")
    }

    /// Keeps other connections from writing until it's dropped, as a stuck program would.
    #[doc(hidden)]
    pub fn hold_for_test(&self) -> impl Drop + '_ {
        struct Held<'a>(&'a Connection);
        impl Drop for Held<'_> {
            fn drop(&mut self) {
                let _ = self.0.execute_batch("ROLLBACK");
            }
        }
        self.conn.execute_batch("BEGIN IMMEDIATE").unwrap();
        Held(&self.conn)
    }

    /// Saves in one statement, so a crash leaves either the old text or the new. Returns false if
    /// there's no such note.
    pub fn save_note(&self, id: i64, body: &str) -> Result<bool> {
        let changed = self
            .conn
            .prepare_cached("UPDATE notes SET title = ?2, body = ?3, updated_at = ?4 WHERE id = ?1 AND (body IS NOT ?3)")?
            .execute(params![id, title_from_body(body), body, now_unix()])?;
        Ok(changed > 0 || self.conn.prepare_cached("SELECT 1 FROM notes WHERE id = ?1")?.exists([id])?)
    }

    /// A note's text, unless it's in the trash or gone.
    pub fn note_body(&self, id: i64) -> Result<Option<String>> {
        self.conn.prepare_cached("SELECT body FROM notes WHERE id = ?1 AND deleted_at IS NULL")?.query_row([id], |r| r.get(0)).optional()
    }

    pub fn note(&self, id: i64) -> Result<Option<NoteSummary>> {
        let sql = format!("SELECT {SUMMARY_COLUMNS} FROM notes n WHERE n.id = ?1");
        self.conn.prepare_cached(&sql)?.query_row([id], summary).optional()
    }

    /// A copy of a note, beside it, titled as a copy.
    pub fn duplicate_note(&self, id: i64) -> Result<Option<i64>> {
        let Some(body) = self.note_body(id)? else { return Ok(None) };
        let folder: Option<i64> = self.conn.query_row("SELECT folder_id FROM notes WHERE id = ?1", [id], |r| r.get(0))?;
        Ok(Some(self.create_note(&body, folder)?))
    }

    /// Notes in `scope`, matching `query` if there is one. Matches come best first; otherwise
    /// pinned notes lead, then `sort`.
    pub fn list_notes(&self, scope: Scope, sort: NoteSort, query: &str, limit: usize) -> Result<Vec<NoteSummary>> {
        let filter = match scope {
            Scope::All => "n.deleted_at IS NULL",
            Scope::Pinned => "n.deleted_at IS NULL AND n.pinned = 1",
            Scope::Folder(_) => "n.deleted_at IS NULL AND n.folder_id = ?2",
            Scope::Unfiled => "n.deleted_at IS NULL AND n.folder_id IS NULL",
            Scope::Trash => "n.deleted_at IS NOT NULL",
        };
        let folder = match scope {
            Scope::Folder(id) => id,
            _ => 0,
        };
        let order = match (scope, sort) {
            (Scope::Trash, _) => "n.deleted_at DESC, n.id DESC",
            (_, NoteSort::Modified) => "n.pinned DESC, n.updated_at DESC, n.id DESC",
            (_, NoteSort::Created) => "n.pinned DESC, n.created_at DESC, n.id DESC",
            (_, NoteSort::Title) => "n.pinned DESC, n.title = '' , n.title COLLATE NOCASE, n.id DESC",
        };
        // Unused numbered parameters are an error, so the folder is always referenced.
        let folder_ref = if matches!(scope, Scope::Folder(_)) { "" } else { " AND ?2 = ?2" };
        match fts_query(query) {
            Some(fts) => {
                let sql = format!(
                    "SELECT {SUMMARY_COLUMNS} FROM notes_fts f JOIN notes n ON n.id = f.rowid
                     WHERE notes_fts MATCH ?1 AND {filter}{folder_ref}
                     ORDER BY bm25(notes_fts, 10.0, 1.0), n.updated_at DESC LIMIT ?3"
                );
                self.conn.prepare_cached(&sql)?.query_map(params![fts, folder, limit as i64], summary)?.collect()
            }
            None if !query.trim().is_empty() => Ok(Vec::new()),
            None => {
                let sql = format!("SELECT {SUMMARY_COLUMNS} FROM notes n WHERE ?1 = ?1 AND {filter}{folder_ref} ORDER BY {order} LIMIT ?3");
                self.conn.prepare_cached(&sql)?.query_map(params![0, folder, limit as i64], summary)?.collect()
            }
        }
    }

    pub fn set_pinned(&self, id: i64, pinned: bool) -> Result<()> {
        self.conn.prepare_cached("UPDATE notes SET pinned = ?2 WHERE id = ?1")?.execute(params![id, pinned as i64])?;
        Ok(())
    }

    pub fn move_note(&self, id: i64, folder: Option<i64>) -> Result<()> {
        self.conn.prepare_cached("UPDATE notes SET folder_id = ?2 WHERE id = ?1")?.execute(params![id, folder])?;
        Ok(())
    }

    pub fn trash_note(&self, id: i64) -> Result<()> {
        self.conn.prepare_cached("UPDATE notes SET deleted_at = ?2 WHERE id = ?1")?.execute(params![id, now_unix()])?;
        Ok(())
    }

    pub fn restore_note(&self, id: i64) -> Result<()> {
        self.conn.prepare_cached("UPDATE notes SET deleted_at = NULL WHERE id = ?1")?.execute([id])?;
        Ok(())
    }

    /// Removes a note for good.
    pub fn delete_note(&self, id: i64) -> Result<()> {
        self.conn.prepare_cached("DELETE FROM notes WHERE id = ?1")?.execute([id])?;
        Ok(())
    }

    /// Removes a note that was never written in, so trying "new note" leaves nothing behind.
    pub fn delete_if_empty(&self, id: i64) -> Result<bool> {
        Ok(self.conn.prepare_cached("DELETE FROM notes WHERE id = ?1 AND trim(body, ' ' || char(9) || char(10) || char(13)) = ''")?.execute([id])? > 0)
    }

    pub fn empty_trash(&self) -> Result<usize> {
        self.conn.prepare_cached("DELETE FROM notes WHERE deleted_at IS NOT NULL")?.execute([])
    }

    /// Removes notes trashed more than `days` ago.
    pub fn purge_trash(&self, days: u32) -> Result<usize> {
        let cutoff = now_unix() - days as i64 * 86_400;
        self.conn.prepare_cached("DELETE FROM notes WHERE deleted_at IS NOT NULL AND deleted_at < ?1")?.execute([cutoff])
    }

    pub fn note_count(&self) -> Result<i64> {
        self.conn.query_row("SELECT count(*) FROM notes WHERE deleted_at IS NULL", [], |r| r.get(0))
    }

    // --- Folders ---

    pub fn folders(&self) -> Result<Vec<Folder>> {
        self.conn
            .prepare_cached(
                "SELECT f.id, f.name, (SELECT count(*) FROM notes n WHERE n.folder_id = f.id AND n.deleted_at IS NULL)
                 FROM folders f ORDER BY f.name COLLATE NOCASE, f.id",
            )?
            .query_map([], |r| Ok(Folder { id: r.get(0)?, name: r.get(1)?, count: r.get(2)? }))?
            .collect()
    }

    pub fn create_folder(&self, name: &str) -> Result<i64> {
        self.conn.prepare_cached("INSERT INTO folders(name, created_at) VALUES (?1, ?2)")?.execute(params![name.trim(), now_unix()])?;
        Ok(self.conn.last_insert_rowid())
    }

    pub fn rename_folder(&self, id: i64, name: &str) -> Result<()> {
        self.conn.prepare_cached("UPDATE folders SET name = ?2 WHERE id = ?1")?.execute(params![id, name.trim()])?;
        Ok(())
    }

    /// Removes a folder. Its notes stay, in no folder.
    pub fn delete_folder(&self, id: i64) -> Result<()> {
        self.conn.prepare_cached("DELETE FROM folders WHERE id = ?1")?.execute([id])?;
        Ok(())
    }

    fn folder_named(&self, name: &str) -> Result<Option<i64>> {
        self.conn.prepare_cached("SELECT id FROM folders WHERE name = ?1 COLLATE NOCASE ORDER BY id LIMIT 1")?.query_row([name], |r| r.get(0)).optional()
    }

    // --- Importing ---

    /// Copies Orbit's notes into a folder named `folder`, reading Orbit's database without
    /// writing to it. Notes imported before are skipped, and trashed ones are left behind.
    pub fn import_orbit(&self, orbit_db: &Path, folder: &str) -> Result<Imported> {
        let source = Connection::open_with_flags(orbit_db, OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX)?;
        source.busy_timeout(std::time::Duration::from_secs(3))?;
        let mut statement = source.prepare("SELECT id, body, created_at, updated_at, pinned FROM notes WHERE deleted_at IS NULL ORDER BY id")?;
        let rows: Vec<(i64, String, i64, i64, i64)> = statement.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)))?.collect::<Result<_>>()?;
        let mut outcome = Imported::default();
        if rows.is_empty() {
            return Ok(outcome);
        }
        let folder_id = match self.folder_named(folder)? {
            Some(id) => id,
            None => self.create_folder(folder)?,
        };
        let tx = self.conn.unchecked_transaction()?;
        for (id, body, created, updated, pinned) in rows {
            let added = tx
                .prepare_cached(
                    "INSERT OR IGNORE INTO notes(title, body, created_at, updated_at, pinned, folder_id, source)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                )?
                .execute(params![title_from_body(&body), body, created, updated, pinned, folder_id, format!("orbit:{id}")])?;
            if added > 0 {
                outcome.added += 1;
            } else {
                outcome.skipped += 1;
            }
        }
        tx.commit()?;
        Ok(outcome)
    }

    /// Bytes SQLite holds in memory for this process.
    pub fn sqlite_memory_bytes() -> i64 {
        unsafe { rusqlite::ffi::sqlite3_memory_used() }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn store() -> Store {
        Store::open_in_memory().unwrap()
    }

    fn ids(notes: &[NoteSummary]) -> Vec<i64> {
        notes.iter().map(|n| n.id).collect()
    }

    #[test]
    fn titles_and_previews_read_without_markdown() {
        assert_eq!(title_from_body("# Shopping\n- [ ] **milk**\n- [x] eggs"), "Shopping");
        assert_eq!(after_title("# Shopping\n- [ ] **milk**\n- [x] eggs"), "milk eggs");
        assert_eq!(title_from_body("---\n## Plans"), "Plans");
        assert_eq!(title_from_body("  \n\n"), "");
    }

    #[test]
    fn create_search_edit() {
        let s = store();
        let id = s.create_note("Ask about turbo fitment", None).unwrap();
        let found = |q: &str| ids(&s.list_notes(Scope::All, NoteSort::Modified, q, 10).unwrap());
        assert_eq!(found("turbo"), vec![id]);
        assert_eq!(found("TUR"), vec![id], "prefix and any case");
        s.save_note(id, "Changed entirely").unwrap();
        assert!(found("turbo").is_empty(), "old text leaves the index");
        assert_eq!(found("changed"), vec![id]);
        assert_eq!(s.note_body(id).unwrap().unwrap(), "Changed entirely");
        assert!(found("zzz").is_empty());
        assert!(found("\"").is_empty(), "punctuation alone finds nothing, without an error");
    }

    #[test]
    fn hostile_search_text_cannot_break_queries() {
        let s = store();
        s.create_note("plain", None).unwrap();
        for q in ["\"", "'", "*", "AND", "OR NOT", "NEAR(", "a:b", "col:x", "---", "()", "\0", "); DROP TABLE notes;--"] {
            assert!(s.list_notes(Scope::All, NoteSort::Modified, q, 5).is_ok(), "{q:?}");
        }
        assert_eq!(s.note_count().unwrap(), 1);
    }

    #[test]
    fn diacritics_match_both_ways() {
        let s = store();
        s.create_note("Résumé notes", None).unwrap();
        assert_eq!(s.list_notes(Scope::All, NoteSort::Modified, "resume", 5).unwrap().len(), 1);
        assert_eq!(s.list_notes(Scope::All, NoteSort::Modified, "RÉSUMÉ", 5).unwrap().len(), 1);
    }

    #[test]
    fn scopes_and_sorting() {
        let s = store();
        let work = s.create_folder("Work").unwrap();
        let a = s.create_note("banana", Some(work)).unwrap();
        let b = s.create_note("Apple", None).unwrap();
        let c = s.create_note("cherry", Some(work)).unwrap();
        s.conn.execute("UPDATE notes SET updated_at = id * 10, created_at = 100 - id", []).unwrap();
        let list = |scope, sort| ids(&s.list_notes(scope, sort, "", 10).unwrap());
        assert_eq!(list(Scope::All, NoteSort::Modified), vec![c, b, a]);
        assert_eq!(list(Scope::All, NoteSort::Created), vec![a, b, c]);
        assert_eq!(list(Scope::All, NoteSort::Title), vec![b, a, c]);
        assert_eq!(list(Scope::Folder(work), NoteSort::Modified), vec![c, a]);
        assert_eq!(list(Scope::Unfiled, NoteSort::Modified), vec![b]);
        s.set_pinned(a, true).unwrap();
        assert_eq!(list(Scope::All, NoteSort::Modified), vec![a, c, b], "pinned first");
        assert_eq!(list(Scope::Pinned, NoteSort::Modified), vec![a]);
        assert_eq!(ids(&s.list_notes(Scope::Folder(work), NoteSort::Modified, "cher", 10).unwrap()), vec![c]);
        assert!(s.list_notes(Scope::Unfiled, NoteSort::Modified, "cher", 10).unwrap().is_empty());
        assert_eq!(s.folders().unwrap(), vec![Folder { id: work, name: "Work".into(), count: 2 }]);
    }

    #[test]
    fn deleting_a_folder_keeps_its_notes() {
        let s = store();
        let folder = s.create_folder("Old").unwrap();
        let id = s.create_note("kept", Some(folder)).unwrap();
        s.delete_folder(folder).unwrap();
        assert_eq!(s.note(id).unwrap().unwrap().folder_id, None);
        assert_eq!(s.note_count().unwrap(), 1);
    }

    #[test]
    fn trash_hides_restores_and_purges() {
        let s = store();
        let a = s.create_note("a", None).unwrap();
        let b = s.create_note("b", None).unwrap();
        s.trash_note(b).unwrap();
        assert_eq!(ids(&s.list_notes(Scope::All, NoteSort::Modified, "", 10).unwrap()), vec![a]);
        assert_eq!(ids(&s.list_notes(Scope::Trash, NoteSort::Modified, "", 10).unwrap()), vec![b]);
        assert_eq!(s.note_body(b).unwrap(), None);
        s.restore_note(b).unwrap();
        assert_eq!(s.note_count().unwrap(), 2);
        s.trash_note(b).unwrap();
        assert_eq!(s.purge_trash(TRASH_DAYS).unwrap(), 0, "recent trash stays");
        s.conn.execute("UPDATE notes SET deleted_at = 1 WHERE id = ?1", [b]).unwrap();
        assert_eq!(s.purge_trash(TRASH_DAYS).unwrap(), 1);
    }

    #[test]
    fn duplicates_and_empty_notes() {
        let s = store();
        let folder = s.create_folder("F").unwrap();
        let a = s.create_note("# Plan\nbody", Some(folder)).unwrap();
        let copy = s.duplicate_note(a).unwrap().unwrap();
        assert_ne!(copy, a);
        assert_eq!(s.note_body(copy).unwrap().unwrap(), "# Plan\nbody");
        assert_eq!(s.note(copy).unwrap().unwrap().folder_id, Some(folder));
        let blank = s.create_note("", None).unwrap();
        assert!(!s.delete_if_empty(a).unwrap());
        s.save_note(blank, " \n\t").unwrap();
        assert!(s.delete_if_empty(blank).unwrap());
        assert_eq!(s.note(blank).unwrap(), None);
    }

    #[test]
    fn unchanged_saves_keep_the_modified_time() {
        let s = store();
        let id = s.create_note("same", None).unwrap();
        s.conn.execute("UPDATE notes SET updated_at = 5", []).unwrap();
        assert!(s.save_note(id, "same").unwrap());
        assert!(!s.save_note(id + 1, "no such note").unwrap());
        assert_eq!(s.note(id).unwrap().unwrap().updated_at, 5);
        s.save_note(id, "different").unwrap();
        assert_ne!(s.note(id).unwrap().unwrap().updated_at, 5);
    }

    #[test]
    fn preview_reads_only_the_head_of_huge_notes() {
        let s = store();
        let huge = format!("Big\n{}", "word ".repeat(500_000));
        s.create_note(&huge, None).unwrap();
        let summary = &s.list_notes(Scope::All, NoteSort::Modified, "", 1).unwrap()[0];
        assert!(summary.preview.chars().count() <= PREVIEW_CHARS + 1);
    }

    #[test]
    fn orbit_import_copies_once_and_leaves_the_source_alone() {
        let dir = std::env::temp_dir().join(format!("slate-import-test-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let orbit = dir.join("orbit.db");
        let _ = std::fs::remove_file(&orbit);
        {
            let source = Connection::open(&orbit).unwrap();
            source
                .execute_batch(
                    "CREATE TABLE notes (id INTEGER PRIMARY KEY, title TEXT NOT NULL, body TEXT NOT NULL, created_at INTEGER NOT NULL,
                     updated_at INTEGER NOT NULL, pinned INTEGER NOT NULL DEFAULT 0, archived INTEGER NOT NULL DEFAULT 0, deleted_at INTEGER);
                     INSERT INTO notes VALUES (1, 'Groceries', '# Groceries\n- milk', 10, 20, 1, 0, NULL);
                     INSERT INTO notes VALUES (2, 'Gone', 'Gone', 10, 20, 0, 0, 30);
                     INSERT INTO notes VALUES (3, 'Idea', 'Idea', 11, 21, 0, 0, NULL);",
                )
                .unwrap();
        }
        let before = std::fs::read(&orbit).unwrap();
        let s = store();
        assert_eq!(s.import_orbit(&orbit, "Orbit").unwrap(), Imported { added: 2, skipped: 0 });
        assert_eq!(s.import_orbit(&orbit, "Orbit").unwrap(), Imported { added: 0, skipped: 2 });
        let notes = s.list_notes(Scope::All, NoteSort::Modified, "", 10).unwrap();
        assert_eq!(notes.len(), 2);
        let groceries = notes.iter().find(|n| n.title == "Groceries").unwrap();
        assert!(groceries.pinned);
        assert_eq!((groceries.created_at, groceries.updated_at), (10, 20));
        assert_eq!(s.folders().unwrap()[0].name, "Orbit");
        assert_eq!(std::fs::read(&orbit).unwrap(), before, "Orbit's file is unchanged");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn reopening_keeps_data_and_newer_databases_are_refused() {
        let dir = std::env::temp_dir().join(format!("slate-open-test-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let path = dir.join("notes.db");
        let _ = std::fs::remove_file(&path);
        {
            let s = Store::open(&path).unwrap();
            s.create_note("kept", None).unwrap();
        }
        assert_eq!(Store::open(&path).unwrap().note_count().unwrap(), 1);
        {
            let conn = Connection::open(&path).unwrap();
            conn.execute_batch("PRAGMA user_version = 99").unwrap();
        }
        assert!(Store::open(&path).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
