use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use chrono::Local;
use rusqlite::Connection;

use crate::db::normalize::{build_search_text, url_host, SEARCH_NORMALIZE_VERSION};

/// Matches `app/src/main/db/db-maintenance.ts` (`SCHEMA_VERSION`).
pub const SCHEMA_VERSION: i32 = 9;
pub const BACKUP_KEEP: usize = 7;
pub const BACKUP_INTERVAL: Duration = Duration::from_secs(24 * 60 * 60);

const BROKEN_MARK: &str = "broken";

#[derive(Debug, Default)]
pub struct InitDbReport {
    pub backup_failed: bool,
    pub schema_migrated: bool,
}

/// Initializes a Shiori SQLite database with full v1.9.x compatibility:
/// - WAL, foreign_keys, cache_size, temp_store PRAGMAs
/// - `PRAGMA quick_check(1)` integrity check
/// - `PRAGMA user_version` forward-compatibility guard
/// - Mandatory backup before schema migration + daily 7-generation `VACUUM INTO` backups
/// - Transactional `CREATE TABLE IF NOT EXISTS`, idempotent `ALTER TABLE`, `images_fts_v2` + triggers
/// - `search_text` and `host` backfill
pub fn init_database(conn: &mut Connection, db_path: &Path) -> Result<InitDbReport, String> {
    let mut report = InitDbReport::default();

    conn.busy_timeout(Duration::from_secs(5))
        .map_err(|e| format!("Failed to set SQLite busy timeout: {e}"))?;

    conn.execute_batch(
        "PRAGMA journal_mode = WAL;
         PRAGMA foreign_keys = ON;
         PRAGMA synchronous = NORMAL;
         PRAGMA cache_size = -16000;
         PRAGMA temp_store = MEMORY;",
    )
    .map_err(|e| format!("Failed to apply SQLite PRAGMAs: {e}"))?;

    let check: String = conn
        .query_row("PRAGMA quick_check(1)", [], |r| r.get(0))
        .map_err(|e| format!("SQLite quick_check failed: {e}"))?;
    if check != "ok" {
        return Err(format!("Database integrity check failed: {check}"));
    }

    let stored_version: i32 = conn
        .query_row("PRAGMA user_version", [], |r| r.get(0))
        .unwrap_or(0);
    if stored_version > SCHEMA_VERSION {
        return Err(format!(
            "Database schema version {stored_version} is newer than supported version {SCHEMA_VERSION}"
        ));
    }

    let has_images_table: bool = conn
        .query_row(
            "SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'images'",
            [],
            |_| Ok(true),
        )
        .unwrap_or(false);
    let schema_will_change = stored_version < SCHEMA_VERSION;

    if has_images_table && schema_will_change {
        backup_database(conn, db_path)?;
        prune_backups(db_path, BACKUP_KEEP);
    } else if has_images_table && backup_is_due(db_path, BACKUP_INTERVAL) {
        if let Err(err) = backup_database(conn, db_path) {
            eprintln!("[db] daily backup failed: {err}");
            report.backup_failed = true;
        } else {
            prune_backups(db_path, BACKUP_KEEP);
        }
    }

    conn.execute_batch("BEGIN IMMEDIATE")
        .map_err(|e| format!("Failed to begin schema transaction: {e}"))?;

    let tx_result = apply_schema_and_backfill(conn, schema_will_change);
    match tx_result {
        Ok(()) => {
            conn.execute_batch("COMMIT")
                .map_err(|e| format!("Failed to commit schema transaction: {e}"))?;
            report.schema_migrated = schema_will_change;
            Ok(report)
        }
        Err(err) => {
            let _ = conn.execute_batch("ROLLBACK");
            Err(err)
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
        "SELECT id, title, memo FROM images"
    } else {
        "SELECT id, title, memo FROM images WHERE search_text IS NULL"
    };
    let pending: Vec<(i64, Option<String>, Option<String>)> = {
        let mut stmt = conn
            .prepare(pending_sql)
            .map_err(|e| format!("Failed to prepare search backfill query: {e}"))?;
        let rows = stmt
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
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
            for (id, title, memo) in &pending {
                let st = build_search_text(title.as_deref(), memo.as_deref());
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

    if schema_will_change {
        conn.execute_batch(&format!("PRAGMA user_version = {SCHEMA_VERSION}"))
            .map_err(|e| format!("Failed to update PRAGMA user_version: {e}"))?;
    }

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

    let escaped = dest.to_string_lossy().replace('\'', "''");
    if let Err(err) = conn.execute_batch(&format!("VACUUM INTO '{escaped}'")) {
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
        .unwrap_or(true)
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
    fn refuses_newer_schema_version() {
        let tmp = tempdir().unwrap();
        let db_path = tmp.path().join("Shiori.db");
        let mut conn = Connection::open(&db_path).unwrap();
        conn.execute_batch("PRAGMA user_version = 99").unwrap();

        let err = init_database(&mut conn, &db_path).expect_err("must reject newer schema");
        assert!(err.contains("newer than supported"));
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
