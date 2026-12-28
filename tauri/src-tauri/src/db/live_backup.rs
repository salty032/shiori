//! A copy of the library that follows it, so that losing Shiori.db does not lose the captures,
//! tags, memos and timesheets added after the last daily backup.
//!
//! `backups/latest-*/` holds a copy taken at launch (`Shiori.db`) and the current contents of
//! every row changed since then (`changes.db`). Changed keys are noted in memory by TEMP
//! triggers and written by a separate connection: a full disk or a damaged copy must never
//! make a normal save fail.
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};
use std::sync::{Mutex, MutexGuard, TryLockError};

use rusqlite::types::Value;
use rusqlite::{params_from_iter, Connection, OpenFlags, OptionalExtension};

use super::schema::backup_dir_for;
use super::ShioriDb;
use crate::system::diag_log::{log_info, log_warn};

pub const LATEST_PREFIX: &str = "latest-";
const STAGING_PREFIX: &str = ".latest-";
const CHANGES_FILE: &str = "changes.db";
// Only the recovery copy is batched. Normal saves commit immediately, and
// checkpoint_for_exit flushes pending edits without waiting for this interval.
const FLUSH_EVERY: Duration = Duration::from_secs(5 * 60);
const RETRY_AFTER: Duration = Duration::from_secs(60);
const ROWS_PER_LOCK: usize = 200;

/// Every table a user can change while Shiori runs, with its key.
/// `app_meta` is written only while the schema is prepared, before the copy is taken.
const TABLES: [(&str, &[&str]); 6] = [
    ("images", &["id"]),
    ("tags", &["id"]),
    ("image_tags", &["image_id", "tag_id"]),
    ("video_frames", &["image_id"]),
    ("timesheets", &["image_id"]),
    ("image_ocr", &["image_id"]),
];

pub(super) struct LiveBackup {
    changes: Connection,
    columns: Vec<Vec<String>>,
}

type Key = (usize, i64, i64);

fn text(err: rusqlite::Error) -> String {
    err.to_string()
}

/// `search_text` is left out: it is rebuilt at launch for rows that lack it.
fn columns(conn: &Connection, table: &str) -> rusqlite::Result<Vec<String>> {
    conn.prepare("SELECT name FROM pragma_table_info(?) WHERE name NOT IN ('search_text', '_deleted')")?
        .query_map([table], |r| r.get(0))?
        .collect()
}

fn quoted(names: &[String]) -> String {
    names.iter().map(|n| format!("\"{n}\"")).collect::<Vec<_>>().join(", ")
}

fn watch_changes(conn: &Connection) -> rusqlite::Result<()> {
    let mut sql = String::from(
        "CREATE TEMP TABLE IF NOT EXISTS shiori_changed(
           t INTEGER, k1 INTEGER, k2 INTEGER, PRIMARY KEY(t, k1, k2)) WITHOUT ROWID;",
    );
    for (i, (table, keys)) in TABLES.iter().enumerate() {
        for (event, rows) in [("INSERT", &["new"][..]), ("UPDATE", &["old", "new"]), ("DELETE", &["old"])] {
            sql += &format!("CREATE TEMP TRIGGER IF NOT EXISTS shiori_{table}_{event} AFTER {event} ON main.{table} BEGIN\n");
            for row in rows {
                let k1 = format!("{row}.{}", keys[0]);
                let k2 = keys.get(1).map_or("0".into(), |k| format!("{row}.{k}"));
                // No OR IGNORE: the outer statement's conflict policy would replace it.
                sql += &format!(
                    "INSERT INTO shiori_changed SELECT {i}, {k1}, {k2} WHERE NOT EXISTS(
                       SELECT 1 FROM shiori_changed WHERE t = {i} AND k1 = {k1} AND k2 = {k2});\n"
                );
            }
            sql += "END;\n";
        }
    }
    conn.execute_batch(&sql)
}

fn create(db_path: &Path, mut wait_for_idle: impl FnMut() -> Result<(), String>) -> Result<LiveBackup, String> {
    wait_for_idle()?;
    let backups = backup_dir_for(db_path);
    std::fs::create_dir_all(&backups).map_err(|e| e.to_string())?;
    let staging = tempfile::Builder::new()
        .prefix(STAGING_PREFIX)
        .tempdir_in(&backups)
        .map_err(|e| e.to_string())?;
    let copy = staging.path().join(db_path.file_name().unwrap_or_default());
    // Its own connection, so that saving never waits for the copy.
    let source = Connection::open_with_flags(
        db_path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .map_err(text)?;
    {
        use rusqlite::backup::{Backup, StepResult};
        let mut dest = Connection::open(&copy).map_err(text)?;
        let backup = Backup::new(&source, &mut dest).map_err(text)?;
        // SQLite releases the source read lock between steps. Never sleep with
        // the application's writer locked, even if replay stays active for hours.
        let mut stalls = 0;
        loop {
            wait_for_idle()?;
            match backup.step(128).map_err(text)? {
                StepResult::Done => break,
                StepResult::More => stalls = 0,
                StepResult::Busy | StepResult::Locked if stalls < 100 => {
                    stalls += 1;
                    std::thread::sleep(Duration::from_millis(50));
                }
                _ => return Err("Shiori.db is busy".into()),
            }
        }
        drop(backup);
        wait_for_idle()?;
        dest.execute_batch("PRAGMA journal_mode = DELETE;").map_err(text)?;
    }
    wait_for_idle()?;
    std::fs::OpenOptions::new()
        .write(true)
        .open(&copy)
        .and_then(|f| f.sync_all())
        .map_err(|e| e.to_string())?;

    let mut all = Vec::new();
    {
        let changes = Connection::open(staging.path().join(CHANGES_FILE)).map_err(text)?;
        for (table, keys) in TABLES {
            let cols = columns(&source, table).map_err(text)?;
            // No declared types, so every value is stored exactly as it was read.
            changes
                .execute_batch(&format!(
                    "CREATE TABLE {table}({}, _deleted, PRIMARY KEY({}));",
                    quoted(&cols),
                    keys.join(", ")
                ))
                .map_err(text)?;
            all.push(cols);
        }
    }
    drop(source);

    wait_for_idle()?;
    let dir = backups.join(format!("{LATEST_PREFIX}{}", uuid::Uuid::new_v4()));
    std::fs::rename(staging.path(), &dir).map_err(|e| e.to_string())?;
    let changes = Connection::open(dir.join(CHANGES_FILE)).map_err(text)?;
    // Only rotate complete copies created by Shiori. Never recursively delete a
    // directory just because its name starts with "latest-" or ".latest-".
    for entry in std::fs::read_dir(&backups).into_iter().flatten().flatten() {
        let old = entry.path();
        if old == dir || !entry.file_type().is_ok_and(|ty| ty.is_dir()) || !is_live_dir(&old) {
            continue;
        }
        let Ok(files) = std::fs::read_dir(&old) else { continue };
        let db_name = db_path.file_name().unwrap_or_default();
        let owned = files.into_iter().all(|f| f.is_ok_and(|f| {
            f.file_type().is_ok_and(|ty| ty.is_file())
                && (f.file_name() == db_name || f.file_name() == CHANGES_FILE)
        }));
        if !owned || !old.join(db_name).is_file() || !old.join(CHANGES_FILE).is_file() {
            continue;
        }
        if let Err(err) = std::fs::remove_file(old.join(db_name))
            .and_then(|_| std::fs::remove_file(old.join(CHANGES_FILE)))
            .and_then(|_| std::fs::remove_dir(&old))
        {
            log_warn(&format!("[live-backup] could not retire {}: {err}", old.display()));
        }
    }
    Ok(LiveBackup { changes, columns: all })
}

fn lock_for_flush<T>(mutex: &Mutex<T>, deadline: Option<Instant>) -> Result<MutexGuard<'_, T>, String> {
    let Some(end) = deadline else {
        return mutex.lock().map_err(|e| e.to_string());
    };
    while Instant::now() < end {
        match mutex.try_lock() {
            Ok(guard) => return Ok(guard),
            Err(TryLockError::Poisoned(e)) => return Err(e.to_string()),
            Err(TryLockError::WouldBlock) => std::thread::sleep(Duration::from_millis(20)),
        }
    }
    Err("exit flush timed out".into())
}

fn take_changed(conn: &Connection, columns: &[Vec<String>]) -> rusqlite::Result<Vec<(Key, Option<Vec<Value>>)>> {
    let keys: Vec<Key> = conn
        .prepare_cached("SELECT t, k1, k2 FROM shiori_changed LIMIT ?")?
        .query_map([ROWS_PER_LOCK as i64], |r| Ok((r.get::<_, i64>(0)? as usize, r.get(1)?, r.get(2)?)))?
        .collect::<Result<_, _>>()?;
    let mut rows = Vec::with_capacity(keys.len());
    for key in keys {
        let (table, names) = TABLES[key.0];
        let cols = &columns[key.0];
        let filter = if names.len() == 2 {
            format!("{} = ?1 AND {} = ?2", names[0], names[1])
        } else {
            format!("{} = ?1 AND ?2 = 0", names[0])
        };
        let row = conn
            .prepare_cached(&format!("SELECT {} FROM main.{table} WHERE {filter}", quoted(cols)))?
            .query_row([key.1, key.2], |r| (0..cols.len()).map(|i| r.get(i)).collect())
            .optional()?;
        rows.push((key, row));
    }
    for (key, _) in &rows {
        conn.prepare_cached("DELETE FROM shiori_changed WHERE t = ? AND k1 = ? AND k2 = ?")?
            .execute((key.0 as i64, key.1, key.2))?;
    }
    Ok(rows)
}

fn write_changed(live: &mut LiveBackup, rows: &[(Key, Option<Vec<Value>>)]) -> rusqlite::Result<()> {
    let tx = live.changes.transaction()?;
    for (key, row) in rows {
        let (table, names) = TABLES[key.0];
        match row {
            Some(values) => {
                let cols = &live.columns[key.0];
                tx.prepare_cached(&format!(
                    "INSERT OR REPLACE INTO {table}({}, _deleted) VALUES({}0)",
                    quoted(cols),
                    "?, ".repeat(cols.len())
                ))?
                .execute(params_from_iter(values))?;
            }
            None if names.len() == 2 => {
                tx.prepare_cached(&format!(
                    "INSERT OR REPLACE INTO {table}({}, {}, _deleted) VALUES(?, ?, 1)", names[0], names[1]
                ))?
                .execute([key.1, key.2])?;
            }
            None => {
                tx.prepare_cached(&format!("INSERT OR REPLACE INTO {table}({}, _deleted) VALUES(?, 1)", names[0]))?
                    .execute([key.1])?;
            }
        }
    }
    tx.commit()
}

impl ShioriDb {
    /// Call once, before anything is written, then `start_live_copy` from a background thread.
    pub fn watch_changes(&self) -> Result<(), String> {
        watch_changes(&*self.conn.lock().map_err(|e| e.to_string())?).map_err(text)
    }

    #[cfg(test)]
    fn start_live_copy(&self) -> Result<(), String> {
        self.copy_when_idle(|| Ok(()))
    }

    fn copy_when_idle(&self, wait_for_idle: impl FnMut() -> Result<(), String>) -> Result<(), String> {
        // Copied before taking the lock, so that quitting never waits for it.
        let live = create(&self.paths.db_path, wait_for_idle)?;
        *self.live_backup.lock().map_err(|e| e.to_string())? = Some(live);
        Ok(())
    }

    /// Writes what changed since the last call. On failure the keys are kept for the next one.
    pub fn flush_live_copy(&self) -> Result<(), String> {
        self.flush_until(None)
    }

    pub(super) fn flush_until(&self, deadline: Option<Instant>) -> Result<(), String> {
        let mut guard = lock_for_flush(&self.live_backup, deadline)?;
        let Some(live) = guard.as_mut() else {
            return Ok(());
        };
        loop {
            let rows = {
                let mut conn = lock_for_flush(&self.conn, deadline)?;
                // One transaction: a failed read must not drop the keys already taken.
                let tx = conn.savepoint().map_err(text)?;
                let rows = take_changed(&tx, &live.columns).map_err(text)?;
                if rows.is_empty() {
                    return Ok(());
                }
                tx.commit().map_err(text)?;
                rows
            };
            if let Err(err) = write_changed(live, &rows) {
                let conn = lock_for_flush(&self.conn, deadline)?;
                for (key, _) in &rows {
                    let _ = conn.execute(
                        "INSERT OR IGNORE INTO shiori_changed VALUES(?, ?, ?)",
                        (key.0 as i64, key.1, key.2),
                    );
                }
                return Err(text(err));
            }
        }
    }

    fn copy_between_recordings(&self, recording: impl Fn() -> bool) -> Result<(), String> {
        self.copy_when_idle(|| {
            while !crate::system::window::is_quitting() {
                if !recording() {
                    return Ok(());
                }
                std::thread::sleep(Duration::from_millis(250));
            }
            Err("shutting down".into())
        })
    }

    pub fn follow_changes_in_background(&self, recording: impl Fn() -> bool + Send + 'static) {
        let db = self.clone();
        std::thread::spawn(move || {
            // Leave the disk to the launch itself. The previous copy stays until this one is done.
            std::thread::sleep(Duration::from_secs(5));
            loop {
                let result = db.copy_between_recordings(&recording);
                if crate::system::window::is_quitting() {
                    return;
                }
                match result {
                    Ok(()) => break,
                    Err(err) => {
                        log_warn(&format!("[live-backup] could not copy the library: {err}"));
                        std::thread::sleep(RETRY_AFTER);
                    }
                }
            }
            log_info("[live-backup] copied the library");
            let mut failing = false;
            while !crate::system::window::is_quitting() {
                match db.flush_live_copy() {
                    Ok(()) => failing = false,
                    Err(err) => {
                        if !failing {
                            log_warn(&format!("[live-backup] could not save recent changes: {err}"));
                        }
                        failing = true;
                    }
                }
                std::thread::sleep(if failing { RETRY_AFTER } else { FLUSH_EVERY });
            }
        });
    }
}

pub(super) fn is_live_dir(dir: &Path) -> bool {
    dir.file_name().and_then(|s| s.to_str())
        .and_then(|s| s.strip_prefix(LATEST_PREFIX))
        .is_some_and(|id| uuid::Uuid::parse_str(id).is_ok())
}

fn changes_beside(backup: &Path) -> Option<PathBuf> {
    let parent = backup.parent()?;
    let name = parent.file_name()?.to_str()?;
    if !is_live_dir(Path::new(name.strip_prefix("kept-").unwrap_or(name))) {
        return None;
    }
    let path = parent.join(CHANGES_FILE);
    let ok = Connection::open_with_flags(&path, OpenFlags::SQLITE_OPEN_READ_ONLY)
        .and_then(|c| c.query_row("PRAGMA quick_check(1)", [], |r| r.get::<_, String>(0)))
        .is_ok_and(|check| check == "ok");
    ok.then_some(path)
}

fn modified(path: &Path) -> Option<SystemTime> {
    std::fs::metadata(path).and_then(|m| m.modified()).ok()
}

/// The moment a backup brings the library back to.
pub fn backup_time(backup: &Path) -> Option<SystemTime> {
    modified(backup).max(changes_beside(backup).and_then(|p| modified(&p)))
}

pub fn changes_contain_images(backup: &Path) -> bool {
    changes_beside(backup).is_some_and(|path| {
        Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)
            .and_then(|c| c.query_row("SELECT EXISTS(SELECT 1 FROM images WHERE _deleted = 0)", [], |r| r.get(0)))
            .unwrap_or(false)
    })
}

/// Brings `db`, a private copy of `backup`, up to the last recorded change.
/// Ok(false) when the backup has no usable changes. After an error `db` must be copied again.
pub fn apply_changes(db: &Path, backup: &Path) -> Result<bool, String> {
    let Some(changes) = changes_beside(backup) else {
        return Ok(false);
    };
    let mut conn = Connection::open(db).map_err(text)?;
    conn.execute_batch("PRAGMA foreign_keys = OFF; PRAGMA journal_mode = MEMORY;").map_err(text)?;
    conn.execute("ATTACH ? AS recent", [changes.to_string_lossy()]).map_err(text)?;
    let run = |tx: &Connection| -> rusqlite::Result<()> {
        // All removals first: a tag name or a path may have moved to another row.
        for (table, keys) in TABLES {
            let keys = keys.join(", ");
            tx.execute_batch(&format!(
                "DELETE FROM main.{table} WHERE ({keys}) IN (SELECT {keys} FROM recent.{table})"
            ))?;
        }
        for (table, _) in TABLES {
            let cols = quoted(
                &tx.prepare("SELECT name FROM pragma_table_info(?, 'recent') WHERE name <> '_deleted'")?
                    .query_map([table], |r| r.get(0))?
                    .collect::<Result<Vec<String>, _>>()?,
            );
            tx.execute_batch(&format!(
                "INSERT INTO main.{table}({cols}) SELECT {cols} FROM recent.{table} WHERE _deleted = 0"
            ))?;
        }
        for (table, _) in TABLES.iter().filter(|(t, _)| !matches!(*t, "images" | "tags")) {
            tx.execute_batch(&format!(
                "DELETE FROM main.{table} WHERE image_id NOT IN (SELECT id FROM main.images)"
            ))?;
        }
        tx.execute_batch("DELETE FROM main.image_tags WHERE tag_id NOT IN (SELECT id FROM main.tags)")
    };
    let tx = conn.transaction().map_err(text)?;
    run(&tx).map_err(text)?;
    tx.commit().map_err(text)?;
    conn.execute_batch("DETACH recent").map_err(text)?;
    let check: String = conn.query_row("PRAGMA quick_check(1)", [], |r| r.get(0)).map_err(text)?;
    if check != "ok" {
        return Err(check);
    }
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(windows)]
    mod recording_cost {
        include!("live_backup_recording_cost.rs");
    }
    use crate::db::schema::{list_recovery_backups, replace_damaged_database, set_backup_aside};
    use crate::system::paths::AppPaths;

    fn library(rows: i64) -> (tempfile::TempDir, ShioriDb) {
        let library = unwatched_library(rows);
        library.1.watch_changes().unwrap();
        library
    }

    fn unwatched_library(rows: i64) -> (tempfile::TempDir, ShioriDb) {
        let tmp = tempfile::tempdir().unwrap();
        let mut paths = AppPaths::resolve_from(tmp.path(), true, None, false).unwrap();
        paths.ensure_initialized().unwrap();
        let db = ShioriDb::open(paths).unwrap();
        exec(&db, &format!(
            "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < {rows})
             INSERT INTO images(id, filepath, captured_at, title, memo, media_type)
             SELECT i, 'C:\\' || i || '.webm', 1700000000000 + i, '作品' || i, 'メモ', 'video' FROM n;
             INSERT INTO tags(id, name) VALUES(1, '作画'), (2, '背景');
             INSERT INTO image_tags(image_id, tag_id) VALUES(1, 1), (2, 1), (3, 2);
             INSERT INTO timesheets(image_id, data) VALUES(1, '[[0,\"1\"]]'), (3, '[[0,\"2\"]]');
             INSERT INTO video_frames(image_id, data) VALUES(1, zeroblob(8)), (3, zeroblob(9));
             INSERT INTO image_ocr(image_id, text) VALUES(3, 'セリフ');"
        ));
        (tmp, db)
    }

    fn exec(db: &ShioriDb, sql: &str) {
        db.conn.lock().unwrap().execute_batch(sql).unwrap();
    }

    fn dump(conn: &Connection) -> Vec<String> {
        let mut out = Vec::new();
        for (table, keys) in TABLES {
            let cols = columns(conn, table).unwrap();
            let mut stmt = conn
                .prepare(&format!("SELECT {} FROM main.{table} ORDER BY {}", quoted(&cols), keys.join(", ")))
                .unwrap();
            let mut rows = stmt.query([]).unwrap();
            while let Some(row) = rows.next().unwrap() {
                let values: Vec<Value> = (0..cols.len()).map(|i| row.get(i).unwrap()).collect();
                out.push(format!("{table} {values:?}"));
            }
        }
        out
    }

    fn edit_everything(db: &ShioriDb) {
        exec(db, "
            INSERT INTO images(filepath, captured_at, title, memo, media_type) VALUES('C:\\new.png', 1, '新作', '', 'image');
            INSERT INTO image_tags(image_id, tag_id) SELECT id, 2 FROM images WHERE title = '新作';
            UPDATE images SET memo = '書き直した' WHERE id = 2;
            UPDATE images SET filepath = 'C:\\swap' WHERE id = 4;
            UPDATE images SET filepath = 'C:\\4.webm' WHERE id = 5;
            UPDATE images SET filepath = 'C:\\5.webm' WHERE id = 4;
            INSERT OR REPLACE INTO timesheets(image_id, data) VALUES(1, '[[8,\"3\"]]');
            INSERT OR REPLACE INTO video_frames(image_id, data) VALUES(2, zeroblob(20));
            DELETE FROM images WHERE id = 3;
            DELETE FROM tags WHERE id = 1;
            INSERT INTO tags(id, name) VALUES(9, '作画');
            INSERT INTO image_tags(image_id, tag_id) VALUES(1, 9);");
    }

    fn lose_and_restore(db: ShioriDb) -> (bool, PathBuf) {
        let path = db.paths.db_path.clone();
        db.checkpoint_for_exit();
        drop(db);
        std::fs::remove_file(&path).unwrap();
        let backup = list_recovery_backups(&path)[0].clone();
        (replace_damaged_database(&path, &backup).unwrap().with_recent_changes, path)
    }

    #[test]
    fn all_library_tables_have_a_backup_key() {
        let (_tmp, db) = library(3);
        let conn = db.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT name FROM pragma_table_list WHERE schema='main' AND type='table'
             AND name NOT LIKE 'sqlite_%' AND name NOT IN ('app_meta', 'legacy_timesheets_pre_v5')"
        ).unwrap();
        let names = stmt.query_map([], |row| row.get::<_, String>(0)).unwrap();
        for name in names {
            let name = name.unwrap();
            let (_, keys) = TABLES.iter().find(|(table, _)| *table == name)
                .unwrap_or_else(|| panic!("Missing backup definition for {name}"));
            let actual = conn.prepare("SELECT name FROM pragma_table_info(?) WHERE pk > 0 ORDER BY pk")
                .unwrap().query_map([&name], |r| r.get::<_, String>(0)).unwrap()
                .collect::<Result<Vec<_>, _>>().unwrap();
            assert_eq!(actual, *keys, "{name}");
        }
    }

    #[test]
    fn unrelated_directories_and_files_survive_rotation() {
        let (_tmp, db) = library(3);
        let backups = backup_dir_for(&db.paths.db_path);
        let extra = format!("latest-{}", uuid::Uuid::new_v4());
        for name in ["latest-project", ".latest-old", &extra] {
            let dir = backups.join(name);
            std::fs::create_dir_all(&dir).unwrap();
            for file in ["original.png", "Shiori.db", CHANGES_FILE] {
                std::fs::write(dir.join(file), b"keep").unwrap();
            }
        }
        db.start_live_copy().unwrap();
        for name in ["latest-project", ".latest-old", &extra] {
            for file in ["original.png", "Shiori.db", CHANGES_FILE] {
                assert_eq!(std::fs::read(backups.join(name).join(file)).unwrap(), b"keep");
            }
        }
    }

    #[test]
    fn exit_flush_limits_waiting_for_both_locks() {
        let (_tmp, db) = library(3);
        db.start_live_copy().unwrap();
        let deadline = || Some(Instant::now() + Duration::from_millis(40));
        let busy = db.live_backup.lock().unwrap();
        assert!(db.flush_until(deadline()).is_err());
        drop(busy);
        let writer = db.conn.lock().unwrap();
        assert!(db.flush_until(deadline()).is_err());
        drop(writer);
        db.flush_live_copy().unwrap();
    }

    #[test]
    fn recording_delays_start_and_pauses_a_partial_copy_without_blocking_edits() {
        let (_tmp, db) = library(3);
        exec(&db, "UPDATE video_frames SET data = zeroblob(2000000) WHERE image_id = 1");
        let dir = backup_dir_for(&db.paths.db_path);
        let staged = || std::fs::read_dir(&dir).into_iter().flatten().flatten()
            .any(|e| e.file_name().to_string_lossy().starts_with(STAGING_PREFIX));
        let calls = std::cell::Cell::new(0);
        db.copy_between_recordings(|| {
            let i = calls.get();
            calls.set(i + 1);
            match i {
                0 | 1 => assert!(!staged()),
                3 => {
                    assert!(staged());
                    assert!(list_recovery_backups(&db.paths.db_path).is_empty());
                    exec(&db, "UPDATE images SET memo = '録画中' WHERE id = 1");
                }
                _ => {}
            }
            matches!(i, 0 | 3)
        }).unwrap();
        assert!(calls.get() > 6 && !staged());
        exec(&db, "UPDATE images SET memo = '再開後' WHERE id = 2");
        db.flush_live_copy().unwrap();
        let expected = dump(&db.conn.lock().unwrap());
        let (complete, path) = lose_and_restore(db);
        assert!(complete);
        assert_eq!(dump(&Connection::open(path).unwrap()), expected);
    }

    #[test]
    fn everything_done_after_the_copy_comes_back() {
        let (_tmp, db) = library(10);
        db.start_live_copy().unwrap();
        exec(&db, "UPDATE images SET title = '途中' WHERE id = 6");
        db.flush_live_copy().unwrap();
        edit_everything(&db);
        let expected = dump(&db.conn.lock().unwrap());
        // The last edits are written when quitting.
        let (complete, path) = lose_and_restore(db);
        assert!(complete);
        let conn = Connection::open(&path).unwrap();
        assert_eq!(dump(&conn), expected);
        let broken: i64 = conn
            .query_row("SELECT COUNT(*) FROM pragma_foreign_key_check", [], |r| r.get(0))
            .unwrap();
        assert_eq!(broken, 0);
        drop(conn);

        // The restored library opens, and its next copy replaces the previous one.
        let mut paths = AppPaths::resolve_from(_tmp.path(), true, None, false).unwrap();
        paths.ensure_initialized().unwrap();
        let db = ShioriDb::open(paths).unwrap();
        db.watch_changes().unwrap();
        db.start_live_copy().unwrap();
        let copies = || std::fs::read_dir(backup_dir_for(&path)).unwrap().flatten()
            .filter(|e| e.file_name().to_string_lossy().contains(LATEST_PREFIX)).count();
        assert_eq!(copies(), 1);
    }

    #[test]
    fn undone_edits_and_new_ids_are_not_disturbed() {
        let (_tmp, db) = library(3);
        db.start_live_copy().unwrap();
        let conn = db.conn.lock().unwrap();
        conn.execute_batch("BEGIN; UPDATE images SET memo = 'x' WHERE id = 1; ROLLBACK;").unwrap();
        let noted = || conn.query_row("SELECT COUNT(*) FROM shiori_changed", [], |r| r.get::<_, i64>(0)).unwrap();
        assert_eq!(noted(), 0);
        let changed = conn
            .execute("INSERT INTO images(filepath, captured_at) VALUES('C:\\n.png', 1)", [])
            .unwrap();
        assert_eq!((changed, conn.last_insert_rowid()), (1, 4));
        assert_eq!(noted(), 1);
    }

    #[test]
    fn a_copy_that_cannot_be_written_never_blocks_saving() {
        let (_tmp, db) = library(3);
        db.start_live_copy().unwrap();
        db.live_backup.lock().unwrap().as_ref().unwrap().changes
            .execute_batch("PRAGMA query_only = ON").unwrap();
        exec(&db, "UPDATE images SET memo = '保存できる' WHERE id = 1");
        assert!(db.flush_live_copy().is_err());
        exec(&db, "UPDATE images SET memo = 'これも' WHERE id = 2");
        // Once it can be written again, nothing from the failed attempt is missing.
        db.live_backup.lock().unwrap().as_ref().unwrap().changes
            .execute_batch("PRAGMA query_only = OFF").unwrap();
        db.flush_live_copy().unwrap();
        let expected = dump(&db.conn.lock().unwrap());
        let (complete, path) = lose_and_restore(db);
        assert!(complete);
        assert_eq!(dump(&Connection::open(path).unwrap()), expected);
    }

    #[test]
    fn damaged_changes_still_leave_the_copy_usable() {
        let (_tmp, db) = library(3);
        let before = dump(&db.conn.lock().unwrap());
        db.start_live_copy().unwrap();
        exec(&db, "UPDATE images SET memo = 'x' WHERE id = 1");
        db.checkpoint_for_exit();
        let path = db.paths.db_path.clone();
        drop(db);
        let backup = list_recovery_backups(&path)[0].clone();
        assert!(backup.parent().unwrap().join(CHANGES_FILE).exists());
        std::fs::write(backup.parent().unwrap().join(CHANGES_FILE), b"not a database").unwrap();
        let restored = replace_damaged_database(&path, &backup).unwrap();
        assert!(!restored.with_recent_changes);
        assert_eq!(dump(&Connection::open(&path).unwrap()), before);
    }

    #[test]
    fn a_declined_copy_keeps_its_changes() {
        let (_tmp, db) = library(3);
        db.start_live_copy().unwrap();
        exec(&db, "UPDATE images SET memo = '後から' WHERE id = 1");
        let expected = dump(&db.conn.lock().unwrap());
        db.checkpoint_for_exit();
        let path = db.paths.db_path.clone();
        drop(db);
        let kept = set_backup_aside(&path, &list_recovery_backups(&path)[0]).unwrap();
        assert_eq!(list_recovery_backups(&path)[0], kept);
        assert!(replace_damaged_database(&path, &kept).unwrap().with_recent_changes);
        assert_eq!(dump(&Connection::open(&path).unwrap()), expected);
    }

    #[test]
    #[ignore = "measurement: cargo test --release -- --ignored --nocapture live_copy_cost"]
    fn live_copy_cost() {
        let (_tmp, db) = library(10_000);
        exec(&db, "INSERT OR REPLACE INTO video_frames(image_id, data) SELECT id, randomblob(8000) FROM images");
        exec(&db, "DELETE FROM shiori_changed");
        let time = |label: &str, work: &dyn Fn()| {
            let started = Instant::now();
            work();
            println!("{label}: {:.1} ms", started.elapsed().as_secs_f64() * 1000.0);
        };
        time("copy", &|| db.start_live_copy().unwrap());
        time("idle flush", &|| db.flush_live_copy().unwrap());
        time("one memo", &|| exec(&db, "UPDATE images SET memo = 'a' WHERE id = 7"));
        time("flush one", &|| db.flush_live_copy().unwrap());
        time("update all", &|| exec(&db, "UPDATE images SET thumb_path = 't' || id"));
        time("flush all", &|| db.flush_live_copy().unwrap());
        let dir = list_recovery_backups(&db.paths.db_path)[0].parent().unwrap().to_path_buf();
        for file in std::fs::read_dir(dir).unwrap().flatten() {
            println!("{:?}: {:.1} MB", file.file_name(), file.metadata().unwrap().len() as f64 / 1e6);
        }
    }
}
