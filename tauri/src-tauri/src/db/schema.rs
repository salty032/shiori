use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use chrono::Local;
use rusqlite::Connection;

use crate::db::live_backup::{apply_changes, backup_time, LATEST_PREFIX};
use crate::db::normalize::{build_search_text_with_ocr, url_host, SEARCH_NORMALIZE_VERSION};

/// Matches `app/src/main/db/db-maintenance.ts` (`SCHEMA_VERSION`).
pub const SCHEMA_VERSION: i32 = 9;
pub const BACKUP_KEEP: usize = 7;
pub const BACKUP_INTERVAL: Duration = Duration::from_secs(24 * 60 * 60);

const BROKEN_MARK: &str = "broken";
const KEPT_PREFIX: &str = "kept-";

#[derive(Debug, Default)]
pub struct InitDbReport {
    pub backup_failed: bool,
    pub schema_migrated: bool,
}

#[derive(Debug, Clone)]
pub enum DbInitError {
    VersionTooNew { stored: i32, supported: i32 },
    MigrationBackupFailed { detail: String },
    Corrupt { detail: String },
    Other { detail: String },
}

impl std::fmt::Display for DbInitError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            DbInitError::VersionTooNew { stored, supported } => write!(
                f,
                "Database schema version {stored} is newer than supported version {supported}"
            ),
            DbInitError::MigrationBackupFailed { detail } => {
                write!(f, "Pre-migration backup failed: {detail}")
            }
            DbInitError::Corrupt { detail } => write!(f, "Database is damaged: {detail}"),
            DbInitError::Other { detail } => write!(f, "{detail}"),
        }
    }
}

/// Returns true for SQLite errors indicating the database file itself is corrupted
/// (`SQLITE_CORRUPT*` or `SQLITE_NOTADB`), and false for transient/environmental errors
/// (`SQLITE_BUSY`, `SQLITE_CANTOPEN`, etc.) where we MUST NOT move or overwrite the DB.
pub fn is_sqlite_corrupt_error(err: &rusqlite::Error) -> bool {
    if let rusqlite::Error::SqliteFailure(ffi_err, _) = err {
        let primary = ffi_err.extended_code & 0xFF;
        return primary == rusqlite::ffi::SQLITE_CORRUPT
            || primary == rusqlite::ffi::SQLITE_NOTADB;
    }
    false
}

fn map_rusqlite_err(context: &str, err: rusqlite::Error) -> DbInitError {
    let detail = format!("{context}: {err}");
    if is_sqlite_corrupt_error(&err) {
        DbInitError::Corrupt { detail }
    } else {
        DbInitError::Other { detail }
    }
}

/// Initializes a Shiori SQLite database with full v1.9.x compatibility:
/// - WAL, foreign_keys, cache_size, temp_store PRAGMAs
/// - `PRAGMA quick_check(1)` integrity check
/// - `PRAGMA user_version` forward-compatibility guard
/// - Mandatory backup before schema migration + daily 7-generation `VACUUM INTO` backups
/// - Transactional `CREATE TABLE IF NOT EXISTS`, idempotent `ALTER TABLE`, `images_fts_v2` + triggers
/// - `search_text` and `host` backfill + packaged one-time `timesheets_cleared`
pub fn init_database(conn: &mut Connection, db_path: &Path) -> Result<InitDbReport, DbInitError> {
    let mut report = InitDbReport::default();

    conn.busy_timeout(Duration::from_secs(5))
        .map_err(|e| map_rusqlite_err("Failed to set SQLite busy timeout", e))?;

    conn.execute_batch(
        "PRAGMA journal_mode = WAL;
         PRAGMA foreign_keys = ON;
         PRAGMA synchronous = NORMAL;
         PRAGMA cache_size = -16000;
         PRAGMA temp_store = MEMORY;",
    )
    .map_err(|e| map_rusqlite_err("Failed to apply SQLite PRAGMAs", e))?;

    let check: String = conn
        .query_row("PRAGMA quick_check(1)", [], |r| r.get(0))
        .map_err(|e| map_rusqlite_err("SQLite quick_check failed", e))?;
    if check != "ok" {
        return Err(DbInitError::Corrupt {
            detail: format!("Database integrity check failed: {check}"),
        });
    }

    let stored_version: i32 = conn
        .query_row("PRAGMA user_version", [], |r| r.get(0))
        .map_err(|e| map_rusqlite_err("Failed to read schema version", e))?;
    if stored_version > SCHEMA_VERSION {
        return Err(DbInitError::VersionTooNew {
            stored: stored_version,
            supported: SCHEMA_VERSION,
        });
    }

    let has_images_table: bool = conn
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'images')",
            [],
            |row| row.get(0),
        )
        .map_err(|e| map_rusqlite_err("Failed to check images table", e))?;
    let schema_will_change = stored_version < SCHEMA_VERSION;

    if has_images_table && schema_will_change {
        backup_database(conn, db_path)
            .map_err(|detail| DbInitError::MigrationBackupFailed { detail })?;
        prune_backups(db_path, BACKUP_KEEP);
    } else if has_images_table && backup_is_due(db_path, BACKUP_INTERVAL) {
        if let Err(err) = backup_database(conn, db_path) {
            crate::system::diag_log::log_error(&format!("[db] daily backup failed: {err}"));
            report.backup_failed = true;
        } else {
            prune_backups(db_path, BACKUP_KEEP);
        }
    }

    conn.execute_batch("BEGIN IMMEDIATE")
        .map_err(|e| map_rusqlite_err("Failed to begin schema transaction", e))?;

    let tx_result = apply_schema_and_backfill(conn, schema_will_change);
    match tx_result {
        Ok(()) => {
            conn.execute_batch("COMMIT")
                .map_err(|e| map_rusqlite_err("Failed to commit schema transaction", e))?;
            report.schema_migrated = schema_will_change;
            Ok(report)
        }
        Err(err) => {
            let _ = conn.execute_batch("ROLLBACK");
            Err(DbInitError::Other { detail: err })
        }
    }
}

fn apply_schema_and_backfill(conn: &Connection, schema_will_change: bool) -> Result<(), String> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS images (
           id           INTEGER PRIMARY KEY AUTOINCREMENT,
           filepath     TEXT    NOT NULL UNIQUE,
           captured_at  INTEGER NOT NULL,
           title        TEXT,
           current_time REAL,
           url          TEXT,
           width        INTEGER,
           height       INTEGER,
           memo         TEXT,
           thumb_path   TEXT,
           media_type   TEXT,
           duration     REAL
         );
         CREATE TABLE IF NOT EXISTS tags (
           id   INTEGER PRIMARY KEY AUTOINCREMENT,
           name TEXT NOT NULL UNIQUE
         );
         CREATE TABLE IF NOT EXISTS image_tags (
           image_id INTEGER NOT NULL,
           tag_id   INTEGER NOT NULL,
           source   TEXT NOT NULL DEFAULT 'manual',
           PRIMARY KEY (image_id, tag_id),
           FOREIGN KEY (image_id) REFERENCES images(id) ON DELETE CASCADE,
           FOREIGN KEY (tag_id)   REFERENCES tags(id)   ON DELETE CASCADE
         );
         CREATE TABLE IF NOT EXISTS video_frames (
           image_id INTEGER PRIMARY KEY,
           data     TEXT NOT NULL,
           FOREIGN KEY (image_id) REFERENCES images(id) ON DELETE CASCADE
         );
         CREATE TABLE IF NOT EXISTS timesheets (
           image_id INTEGER PRIMARY KEY,
           data     TEXT NOT NULL,
           FOREIGN KEY (image_id) REFERENCES images(id) ON DELETE CASCADE
         );
         CREATE TABLE IF NOT EXISTS image_ocr (
           image_id INTEGER PRIMARY KEY,
           text     TEXT NOT NULL,
           FOREIGN KEY (image_id) REFERENCES images(id) ON DELETE CASCADE
         );
         CREATE TABLE IF NOT EXISTS app_meta (
           key   TEXT PRIMARY KEY,
           value TEXT NOT NULL
         );
         CREATE INDEX IF NOT EXISTS idx_images_captured_at ON images(captured_at);
         CREATE INDEX IF NOT EXISTS idx_image_tags_image   ON image_tags(image_id);
         CREATE INDEX IF NOT EXISTS idx_image_tags_tag     ON image_tags(tag_id);
         CREATE INDEX IF NOT EXISTS idx_image_tags_source  ON image_tags(source);",
    )
    .map_err(|e| format!("Failed to create core tables: {e}"))?;

    for alter in [
        "ALTER TABLE images ADD COLUMN managed_sha256 TEXT",
        "ALTER TABLE images ADD COLUMN url TEXT",
        "ALTER TABLE images ADD COLUMN memo TEXT",
        "ALTER TABLE images ADD COLUMN thumb_path TEXT",
        "ALTER TABLE images ADD COLUMN media_type TEXT",
        "ALTER TABLE images ADD COLUMN duration REAL",
        "ALTER TABLE images ADD COLUMN fps REAL",
        "ALTER TABLE images ADD COLUMN host TEXT",
        "ALTER TABLE images ADD COLUMN source TEXT NOT NULL DEFAULT 'capture'",
        "ALTER TABLE images ADD COLUMN uncaptured_frames INTEGER",
        "ALTER TABLE images ADD COLUMN search_text TEXT",
        "ALTER TABLE images ADD COLUMN ambiguous_frames INTEGER",
        "ALTER TABLE images ADD COLUMN source_frames INTEGER",
        "ALTER TABLE images ADD COLUMN unreported_frames INTEGER",
        "ALTER TABLE images ADD COLUMN misaligned_frames INTEGER",
        "ALTER TABLE images ADD COLUMN anime_missing_frames INTEGER",
        "ALTER TABLE images ADD COLUMN frames_rechecked_with INTEGER",
        "ALTER TABLE images ADD COLUMN original_captured_at INTEGER",
    ] {
        add_column_if_missing(conn, alter)?;
    }

    for legacy_col in ["colors", "unreported_measured"] {
        let exists: bool = conn
            .query_row(
                "SELECT 1 FROM pragma_table_info('images') WHERE name = ?",
                [legacy_col],
                |_| Ok(true),
            )
            .unwrap_or(false);
        if exists {
            conn.execute_batch(&format!("ALTER TABLE images DROP COLUMN {legacy_col}"))
                .map_err(|e| format!("Failed to drop legacy column {legacy_col}: {e}"))?;
        }
    }

    conn.execute_batch(
        "CREATE INDEX IF NOT EXISTS idx_images_host        ON images(host);
         CREATE INDEX IF NOT EXISTS idx_images_cat         ON images(captured_at, id);
         CREATE INDEX IF NOT EXISTS idx_images_host_cat    ON images(host, captured_at, id);
         CREATE INDEX IF NOT EXISTS idx_images_src_cat     ON images(source, captured_at);
         CREATE INDEX IF NOT EXISTS idx_image_tags_src_tag ON image_tags(source, tag_id);
         DROP TABLE IF EXISTS images_fts;
         CREATE VIRTUAL TABLE IF NOT EXISTS images_fts_v2 USING fts5(
           search_text, content='images', content_rowid='id', tokenize='trigram'
         );
         DROP TRIGGER IF EXISTS images_fts_ai;
         CREATE TRIGGER images_fts_ai AFTER INSERT ON images BEGIN
           INSERT INTO images_fts_v2(rowid, search_text) VALUES (new.id, new.search_text);
         END;
         DROP TRIGGER IF EXISTS images_fts_ad;
         CREATE TRIGGER images_fts_ad AFTER DELETE ON images BEGIN
           INSERT INTO images_fts_v2(images_fts_v2, rowid, search_text) VALUES('delete', old.id, old.search_text);
         END;
         DROP TRIGGER IF EXISTS images_fts_au;
         CREATE TRIGGER images_fts_au AFTER UPDATE OF search_text ON images BEGIN
           INSERT INTO images_fts_v2(images_fts_v2, rowid, search_text) VALUES('delete', old.id, old.search_text);
           INSERT INTO images_fts_v2(rowid, search_text) VALUES (new.id, new.search_text);
         END;",
    )
    .map_err(|e| format!("Failed to initialize indexes and FTS5: {e}"))?;

    let applied_norm: Option<String> = conn
        .query_row(
            "SELECT value FROM app_meta WHERE key = 'search_normalize_version'",
            [],
            |r| r.get(0),
        )
        .ok();
    let expected_norm = SEARCH_NORMALIZE_VERSION.to_string();
    let rebuild_all_search = applied_norm.as_deref() != Some(expected_norm.as_str());

    if rebuild_all_search {
        rebuild_fts_index(conn)?;
    }

    let pending_sql = if rebuild_all_search {
        "SELECT i.id, i.title, i.memo, o.text FROM images i LEFT JOIN image_ocr o ON o.image_id = i.id"
    } else {
        "SELECT i.id, i.title, i.memo, o.text FROM images i LEFT JOIN image_ocr o ON o.image_id = i.id WHERE i.search_text IS NULL"
    };
    let pending: Vec<(i64, Option<String>, Option<String>, Option<String>)> = {
        let mut stmt = conn
            .prepare(pending_sql)
            .map_err(|e| format!("Failed to prepare search backfill query: {e}"))?;
        let rows = stmt
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))
            .map_err(|e| format!("Failed to query search backfill rows: {e}"))?;
        let mut items = Vec::new();
        for row in rows {
            items.push(row.map_err(|e| e.to_string())?);
        }
        items
    };

    if !pending.is_empty() {
        let write_search = |c: &Connection| -> Result<(), rusqlite::Error> {
            let mut stmt = c.prepare("UPDATE images SET search_text = ? WHERE id = ?")?;
            for (id, title, memo, ocr) in &pending {
                let st = build_search_text_with_ocr(title.as_deref(), memo.as_deref(), ocr.as_deref());
                stmt.execute(rusqlite::params![st, id])?;
            }
            Ok(())
        };

        if let Err(err) = write_search(conn) {
            if is_corrupt_vtab_error(&err) {
                rebuild_fts_index(conn)?;
                write_search(conn)
                    .map_err(|e| format!("Failed to backfill search_text after FTS rebuild: {e}"))?;
            } else {
                return Err(format!("Failed to backfill search_text: {err}"));
            }
        }
    }

    if rebuild_all_search {
        conn.execute(
            "INSERT INTO app_meta (key, value) VALUES ('search_normalize_version', ?)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            [&expected_norm],
        )
        .map_err(|e| format!("Failed to update search_normalize_version: {e}"))?;
    }

    // Backfill `host` for rows that have a URL but no host yet
    let pending_hosts: Vec<(i64, String)> = {
        let mut stmt = conn
            .prepare("SELECT id, url FROM images WHERE host IS NULL AND url IS NOT NULL")
            .map_err(|e| format!("Failed to prepare host backfill query: {e}"))?;
        let rows = stmt
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
            .map_err(|e| format!("Failed to query host backfill rows: {e}"))?;
        let mut items = Vec::new();
        for row in rows {
            items.push(row.map_err(|e| e.to_string())?);
        }
        items
    };
    if !pending_hosts.is_empty() {
        let mut stmt = conn
            .prepare("UPDATE images SET host = ? WHERE id = ?")
            .map_err(|e| format!("Failed to prepare host backfill update: {e}"))?;
        for (id, url) in pending_hosts {
            let host = url_host(&url).unwrap_or_default();
            stmt.execute(rusqlite::params![host, id])
                .map_err(|e| format!("Failed to update host: {e}"))?;
        }
    }

    if !cfg!(debug_assertions) {
        migrate_legacy_timesheets(conn).map_err(|e| format!("Timesheet migration failed: {e}"))?;
    }

    if schema_will_change {
        conn.execute_batch(&format!("PRAGMA user_version = {SCHEMA_VERSION}"))
            .map_err(|e| format!("Failed to update PRAGMA user_version: {e}"))?;
    }

    Ok(())
}

// Old frame numbers were unreliable before v5. A missing marker alone is
// insufficient evidence that a user's current timesheets belong to that era.
fn migrate_legacy_timesheets(conn: &Connection) -> rusqlite::Result<()> {
    let marked: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM app_meta WHERE key = 'timesheets_cleared')",
        [],
        |row| row.get(0),
    )?;
    if marked {
        return Ok(());
    }
    let version: i32 = conn.query_row("PRAGMA user_version", [], |row| row.get(0))?;
    if version < 5 && conn.query_row("SELECT EXISTS(SELECT 1 FROM timesheets)", [], |r| r.get(0))? {
        // Keep a recoverable copy in the same transaction, outside the active frame table.
        conn.execute_batch(
            "CREATE TABLE legacy_timesheets_pre_v5 AS SELECT * FROM timesheets;
             DELETE FROM timesheets;",
        )?;
    }
    conn.execute("INSERT INTO app_meta (key, value) VALUES ('timesheets_cleared', '1')", [])?;
    Ok(())
}

fn add_column_if_missing(conn: &Connection, sql: &str) -> Result<(), String> {
    match conn.execute_batch(sql) {
        Ok(()) => Ok(()),
        Err(err) => {
            let msg = err.to_string().to_ascii_lowercase();
            if msg.contains("duplicate column") {
                Ok(())
            } else {
                Err(format!("Schema migration failed ({sql}): {err}"))
            }
        }
    }
}

fn is_corrupt_vtab_error(err: &rusqlite::Error) -> bool {
    matches!(
        err,
        rusqlite::Error::SqliteFailure(ffi_err, _) if ffi_err.extended_code == rusqlite::ffi::SQLITE_CORRUPT_VTAB
    )
}

fn rebuild_fts_index(conn: &Connection) -> Result<(), String> {
    if conn
        .execute_batch("INSERT INTO images_fts_v2(images_fts_v2) VALUES('rebuild')")
        .is_ok()
    {
        return Ok(());
    }
    conn.execute_batch(
        "DROP TABLE IF EXISTS images_fts_v2;
         CREATE VIRTUAL TABLE images_fts_v2 USING fts5(
           search_text, content='images', content_rowid='id', tokenize='trigram'
         );
         INSERT INTO images_fts_v2(images_fts_v2) VALUES('rebuild');",
    )
    .map_err(|e| format!("Failed to recreate FTS5 index: {e}"))
}

pub fn backup_dir_for(db_path: &Path) -> PathBuf {
    db_path
        .parent()
        .unwrap_or_else(|| Path::new("."))
        .join("backups")
}

fn db_stem(db_path: &Path) -> String {
    db_path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("Shiori")
        .to_string()
}

fn quote_path(path: &Path) -> String {
    format!("'{}'", path.to_string_lossy().replace('\'', "''"))
}

pub fn backup_database(conn: &Connection, db_path: &Path) -> Result<PathBuf, String> {
    let dir = backup_dir_for(db_path);
    std::fs::create_dir_all(&dir)
        .map_err(|e| format!("Failed to create backup dir {}: {e}", dir.display()))?;

    let stem = db_stem(db_path);
    let stamp = Local::now().format("%Y%m%d-%H%M%S").to_string();
    let mut dest = dir.join(format!("{stem}-{stamp}.db"));
    let mut serial = 2u32;
    while dest.exists() {
        dest = dir.join(format!("{stem}-{stamp}-{serial}.db"));
        serial += 1;
    }

    if let Err(err) = conn.execute_batch(&format!("VACUUM INTO {}", quote_path(&dest))) {
        let _ = std::fs::remove_file(&dest);
        return Err(format!("VACUUM INTO backup failed: {err}"));
    }
    Ok(dest)
}

pub fn list_backups(db_path: &Path) -> Vec<PathBuf> {
    let dir = backup_dir_for(db_path);
    let Ok(entries) = std::fs::read_dir(&dir) else {
        return Vec::new();
    };
    let prefix = format!("{}-", db_stem(db_path));
    let broken_needle = format!("-{BROKEN_MARK}-");

    let mut items: Vec<(PathBuf, SystemTime)> = entries
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name().to_string_lossy().to_string();
            if !name.starts_with(&prefix)
                || !name.ends_with(".db")
                || name.contains(&broken_needle)
            {
                return None;
            }
            let mtime = entry
                .metadata()
                .ok()
                .and_then(|m| m.modified().ok())
                .unwrap_or(SystemTime::UNIX_EPOCH);
            Some((entry.path(), mtime))
        })
        .collect();

    items.sort_by(|a, b| b.1.cmp(&a.1));
    items.into_iter().map(|(p, _)| p).collect()
}

/// Copies a damaged database can be restored from, newest first. Unlike `list_backups` this
/// includes the copy that follows the library (`live_backup`), the snapshots taken before the
/// v2 upgrade and the copies kept by `set_backup_aside`, which rotation must never remove.
pub fn list_recovery_backups(db_path: &Path) -> Vec<PathBuf> {
    let name = db_path.file_name().unwrap_or_default();
    let mut items = list_backups(db_path);
    if let Ok(entries) = std::fs::read_dir(backup_dir_for(db_path)) {
        items.extend(
            entries
                .flatten()
                .filter(|e| {
                    let name = e.file_name().to_string_lossy().to_string();
                    name.starts_with("pre-v2") || name.starts_with(KEPT_PREFIX)
                        || super::live_backup::is_live_dir(&e.path())
                })
                .map(|e| e.path().join(name))
                .filter(|p| p.is_file()),
        );
    }
    items.sort_by_cached_key(|p| std::cmp::Reverse(backup_time(p)));
    items
}

/// Moves a backup to where nothing removes it. A rename needs no disk space and keeps its date.
pub fn set_backup_aside(db_path: &Path, backup: &Path) -> std::io::Result<PathBuf> {
    let parent = backup.parent().unwrap_or(backup);
    let parent_name = parent.file_name().unwrap_or_default().to_string_lossy();
    if parent_name.starts_with(LATEST_PREFIX) {
        let dir = backup_dir_for(db_path).join(format!("{KEPT_PREFIX}{parent_name}"));
        std::fs::rename(parent, &dir)?;
        return Ok(dir.join(backup.file_name().unwrap_or_default()));
    }
    let stem = backup.file_stem().unwrap_or_default().to_string_lossy();
    let dir = backup_dir_for(db_path).join(format!("{KEPT_PREFIX}{stem}-{}", uuid::Uuid::new_v4()));
    // Never replace a previously kept backup, even when filenames collide.
    std::fs::create_dir(&dir)?;
    let kept = dir.join(db_path.file_name().unwrap_or_default());
    if let Err(err) = std::fs::rename(backup, &kept) {
        let _ = std::fs::remove_dir(&dir);
        return Err(err);
    }
    Ok(kept)
}

pub fn backup_is_due(db_path: &Path, interval: Duration) -> bool {
    let Some(newest) = list_backups(db_path).into_iter().next() else {
        return true;
    };
    let Ok(mtime) = std::fs::metadata(&newest).and_then(|m| m.modified()) else {
        return true;
    };
    SystemTime::now()
        .duration_since(mtime)
        .map(|elapsed| elapsed >= interval)
        .unwrap_or(false)
}

pub fn prune_backups(db_path: &Path, keep: usize) -> Vec<PathBuf> {
    let mut removed = Vec::new();
    for path in list_backups(db_path).into_iter().skip(keep) {
        if std::fs::remove_file(&path).is_ok() {
            removed.push(path);
        }
    }
    removed
}

pub struct Restored {
    /// Where the damaged file was kept. Nothing is there if Shiori.db was missing.
    pub broken: PathBuf,
    pub with_recent_changes: bool,
}

/// SQLite must not replay a missing library's journals into a new, empty one.
pub fn quarantine_orphan_journals(db_path: &Path) -> std::io::Result<()> {
    let dir = backup_dir_for(db_path);
    let prefix = format!("{}-{BROKEN_MARK}-{}.db", db_stem(db_path), uuid::Uuid::new_v4());
    for suffix in ["-wal", "-shm", "-journal"] {
        let src = PathBuf::from(format!("{}{suffix}", db_path.display()));
        if src.try_exists()? {
            std::fs::create_dir_all(&dir)?;
            std::fs::rename(src, dir.join(format!("{prefix}{suffix}")))?;
        }
    }
    Ok(())
}

/// Stage the restore before touching the broken DB. Avoid a missing Shiori.db
/// on restart if the disk fills up during recovery.
pub fn replace_damaged_database(db_path: &Path, backup: &Path) -> Result<Restored, String> {
    fn stage(dir: &Path, backup: &Path) -> std::io::Result<tempfile::NamedTempFile> {
        let mut staged = tempfile::NamedTempFile::new_in(dir)?;
        std::io::copy(&mut std::fs::File::open(backup)?, &mut staged)?;
        Ok(staged)
    }
    fn replace(db_path: &Path, backup: &Path) -> std::io::Result<Restored> {
        let dir = backup_dir_for(db_path);
        std::fs::create_dir_all(&dir)?;
        let broken = dir.join(format!("{}-{BROKEN_MARK}-{}.db", db_stem(db_path), uuid::Uuid::new_v4()));
        let mut staged = stage(&dir, backup)?;
        let with_recent_changes = match apply_changes(staged.path(), backup) {
            Ok(applied) => applied,
            Err(err) => {
                crate::system::diag_log::log_warn(&format!("[live-backup] recent changes not restored: {err}"));
                drop(staged);
                staged = stage(&dir, backup)?;
                false
            }
        };
        staged.as_file().sync_all()?;
        // A lost database has no file to keep, but its old WAL must still be moved away.
        if db_path.try_exists()? {
            let mut saved = std::fs::OpenOptions::new().create_new(true).write(true).open(&broken)?;
            std::io::copy(&mut std::fs::File::open(db_path)?, &mut saved)?;
            saved.sync_all()?;
        }
        let mut moved = Vec::new();
        let result = (|| {
            for suffix in ["-wal", "-shm", "-journal"] {
                let src = PathBuf::from(format!("{}{suffix}", db_path.display()));
                if src.try_exists()? {
                    let dst = PathBuf::from(format!("{}{suffix}", broken.display()));
                    std::fs::rename(&src, &dst)?;
                    moved.push((src, dst));
                }
            }
            staged.persist(db_path).map_err(|e| e.error)?;
            Ok(Restored { broken, with_recent_changes })
        })();
        if result.is_err() {
            for (src, dst) in moved {
                std::fs::rename(dst, src)?;
            }
        }
        result
    }
    replace(db_path, backup).map_err(|err| format!("{}: {err}", backup.display()))
}

fn restore_marker_path(db_path: &Path) -> PathBuf {
    db_path
        .parent()
        .unwrap_or_else(|| Path::new("."))
        .join(".db-restored")
}

pub fn write_restore_marker(db_path: &Path, backup_date: &str) {
    let _ = std::fs::write(restore_marker_path(db_path), backup_date);
}

pub fn consume_restore_marker(db_path: &Path) -> Option<String> {
    let p = restore_marker_path(db_path);
    let content = std::fs::read_to_string(&p).ok()?;
    let _ = std::fs::remove_file(&p);
    let trimmed = content.trim().to_string();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn initializes_fresh_db_to_schema_v9_with_fts5() {
        let tmp = tempdir().unwrap();
        let db_path = tmp.path().join("Shiori.db");
        let mut conn = Connection::open(&db_path).unwrap();

        let report = init_database(&mut conn, &db_path).unwrap();
        assert!(report.schema_migrated);

        let ver: i32 = conn
            .query_row("PRAGMA user_version", [], |r| r.get(0))
            .unwrap();
        assert_eq!(ver, SCHEMA_VERSION);

        // Second init should be idempotent and not migrate again
        let report2 = init_database(&mut conn, &db_path).unwrap();
        assert!(!report2.schema_migrated);
    }

    #[test]
    fn packaged_migration_keeps_edits_even_if_marker_is_missing() {
        for version in [4, 5, 9] {
            let conn = Connection::open_in_memory().unwrap();
            conn.execute_batch(&format!(
                "PRAGMA user_version={version};
                 CREATE TABLE app_meta(key TEXT PRIMARY KEY, value TEXT);
                 CREATE TABLE timesheets(image_id INTEGER PRIMARY KEY, data TEXT);
                 INSERT INTO timesheets VALUES (1,'edits');"
            )).unwrap();
            migrate_legacy_timesheets(&conn).unwrap();
            let table = if version < 5 { "legacy_timesheets_pre_v5" } else { "timesheets" };
            let text: String = conn.query_row(&format!("SELECT data FROM {table}"), [], |r| r.get(0)).unwrap();
            assert_eq!(text, "edits");
            conn.execute("INSERT INTO timesheets VALUES(2,'new')", []).unwrap();
            migrate_legacy_timesheets(&conn).unwrap();
            assert_eq!(conn.query_row("SELECT data FROM timesheets WHERE image_id=2", [], |r| r.get::<_, String>(0)).unwrap(), "new");
        }
    }

    #[test]
    fn refuses_newer_schema_version() {
        let tmp = tempdir().unwrap();
        let db_path = tmp.path().join("Shiori.db");
        let mut conn = Connection::open(&db_path).unwrap();
        conn.execute_batch("PRAGMA user_version = 99").unwrap();

        let err = init_database(&mut conn, &db_path).expect_err("must reject newer schema");
        assert!(matches!(err, DbInitError::VersionTooNew { stored: 99, supported: SCHEMA_VERSION }));
    }

    #[test]
    fn set_aside_and_restore_exclude_broken_files_from_clean_backups() {
        let tmp = tempdir().unwrap();
        let db_path = tmp.path().join("Shiori.db");
        let mut conn = Connection::open(&db_path).unwrap();
        init_database(&mut conn, &db_path).unwrap();
        let backup = backup_database(&conn, &db_path).unwrap();
        drop(conn);

        // Simulate stale sidecars & broken DB
        let wal = PathBuf::from(format!("{}-wal", db_path.display()));
        std::fs::write(&wal, b"stale-wal").unwrap();
        assert!(replace_damaged_database(&db_path, &tmp.path().join("missing")).is_err());
        assert!(db_path.exists() && wal.exists());
        let moved = replace_damaged_database(&db_path, &backup).unwrap().broken;
        assert!(moved.is_file());
        assert!(db_path.exists());
        assert!(!wal.exists());
        assert_eq!(std::fs::read(format!("{}-wal", moved.display())).unwrap(), b"stale-wal");

        // Clean backups list must exclude `-broken-` file
        let clean = list_backups(&db_path);
        assert_eq!(clean.len(), 1);
        assert_eq!(clean[0], backup);

        write_restore_marker(&db_path, "2026-12-10");
        assert_eq!(consume_restore_marker(&db_path).as_deref(), Some("2026-12-10"));
        assert_eq!(consume_restore_marker(&db_path), None);
    }

    #[test]
    fn backs_up_and_migrates_legacy_db_with_backfill() {
        let tmp = tempdir().unwrap();
        let db_path = tmp.path().join("Shiori.db");
        let mut conn = Connection::open(&db_path).unwrap();
        conn.execute_batch(
            "CREATE TABLE images (
               id INTEGER PRIMARY KEY AUTOINCREMENT,
               filepath TEXT NOT NULL UNIQUE,
               captured_at INTEGER NOT NULL,
               title TEXT,
               url TEXT,
               colors TEXT
             );
             INSERT INTO images (filepath, captured_at, title, url)
             VALUES ('C:\\a.png', 1700000000000, 'ｱﾆﾒ 第１話', 'https://www.abema.tv/watch/1');
             PRAGMA user_version = 2;",
        )
        .unwrap();

        init_database(&mut conn, &db_path).unwrap();

        let backups = list_backups(&db_path);
        assert_eq!(backups.len(), 1);

        let (host, search_text): (Option<String>, Option<String>) = conn
            .query_row("SELECT host, search_text FROM images WHERE id = 1", [], |r| {
                Ok((r.get(0)?, r.get(1)?))
            })
            .unwrap();
        assert_eq!(host.as_deref(), Some("abema.tv"));
        assert_eq!(search_text.as_deref(), Some("あにめ第1話\n"));

        // Verify FTS5 trigram trigger works
        let hit: i64 = conn
            .query_row(
                "SELECT rowid FROM images_fts_v2 WHERE images_fts_v2 MATCH '\"あにめ\"'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(hit, 1);
    }
}
