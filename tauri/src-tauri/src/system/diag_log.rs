//! Rolling diagnostic log (`logs/main.log` + `logs/main.old.log`) and panic hook.
//!
//! Because the Windows release binary uses `#![windows_subsystem = "windows"]`, `eprintln!` goes
//! nowhere on end-user machines. This module persists startup/shutdown milestones, warnings,
//! errors, and panics to `<data_dir>/logs/main.log` (capped at 2 MB × 2 generations = 4 MB max),
//! and also records verbose `[info]` lines when `<data_dir>/diag-log.on` exists (matching
//! Electron's `app/src/main/system/diag-log.ts`).

use std::fs::{File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

use chrono::Local;

const DIAG_MARKER: &str = "diag-log.on";
const MAX_LOG_BYTES: u64 = 2 * 1024 * 1024;

struct LoggerState {
    log_path: PathBuf,
    old_path: PathBuf,
    verbose: bool,
    file: Option<File>,
    written: u64,
}

static LOGGER: OnceLock<Mutex<LoggerState>> = OnceLock::new();

impl LoggerState {
    fn open_or_rotate(log_path: &Path, old_path: &Path) -> (Option<File>, u64) {
        if let Some(parent) = log_path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        if let Ok(meta) = std::fs::metadata(log_path) {
            if meta.len() >= MAX_LOG_BYTES {
                let _ = std::fs::remove_file(old_path);
                let _ = std::fs::rename(log_path, old_path);
            }
        }
        let file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(log_path)
            .ok();
        let size = file
            .as_ref()
            .and_then(|f| f.metadata().ok())
            .map(|m| m.len())
            .unwrap_or(0);
        (file, size)
    }

    fn write_line(&mut self, level: &str, msg: &str) {
        if level == "info" && !self.verbose {
            return;
        }
        if self.written >= MAX_LOG_BYTES {
            self.file = None;
            let (f, sz) = Self::open_or_rotate(&self.log_path, &self.old_path);
            self.file = f;
            self.written = sz;
        }
        let Some(ref mut f) = self.file else {
            return;
        };
        let ts = Local::now().format("%Y-%m-%d %H:%M:%S%.3f");
        let line = if level == "lifecycle" || level == "info" {
            format!("{ts} {msg}\n")
        } else {
            format!("{ts} [{level}] {msg}\n")
        };
        if f.write_all(line.as_bytes()).is_ok() {
            let _ = f.flush();
            self.written = self.written.saturating_add(line.len() as u64);
        }
    }
}

/// Initializes `<data_dir>/logs/main.log` and installs a global panic hook so crashes on any
/// thread are recorded before exit. Best-effort: never fails or blocks startup.
pub fn init_diag_log(data_dir: &Path, version: &str, hidden: bool) {
    let log_dir = data_dir.join("logs");
    let log_path = log_dir.join("main.log");
    let old_path = log_dir.join("main.old.log");
    let verbose = data_dir.join(DIAG_MARKER).is_file();

    let (file, written) = LoggerState::open_or_rotate(&log_path, &old_path);
    let _ = LOGGER.set(Mutex::new(LoggerState {
        log_path,
        old_path,
        verbose,
        file,
        written,
    }));

    install_panic_hook();
    log_lifecycle(&format!(
        "[startup] Shiori {version} started{}{}",
        if hidden { " (--hidden)" } else { "" },
        if verbose { " [diag-log.on]" } else { "" }
    ));
}

fn install_panic_hook() {
    let prev = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let thread_name = std::thread::current()
            .name()
            .unwrap_or("unnamed")
            .to_string();
        let loc = info
            .location()
            .map(|l| format!("{}:{}:{}", l.file(), l.line(), l.column()))
            .unwrap_or_else(|| "unknown".to_string());
        let payload = if let Some(s) = info.payload().downcast_ref::<&str>() {
            (*s).to_string()
        } else if let Some(s) = info.payload().downcast_ref::<String>() {
            s.clone()
        } else {
            "non-string panic payload".to_string()
        };
        log_error(&format!("[panic] thread={thread_name} at {loc}: {payload}"));
        prev(info);
    }));
}

pub fn log_lifecycle(msg: &str) {
    eprintln!("{msg}");
    if let Some(lock) = LOGGER.get() {
        if let Ok(mut st) = lock.lock() {
            st.write_line("lifecycle", msg);
        }
    }
}

pub fn log_info(msg: &str) {
    eprintln!("{msg}");
    if let Some(lock) = LOGGER.get() {
        if let Ok(mut st) = lock.lock() {
            st.write_line("info", msg);
        }
    }
}

pub fn log_warn(msg: &str) {
    eprintln!("{msg}");
    if let Some(lock) = LOGGER.get() {
        if let Ok(mut st) = lock.lock() {
            st.write_line("warn", msg);
        }
    }
}

pub fn log_error(msg: &str) {
    eprintln!("{msg}");
    if let Some(lock) = LOGGER.get() {
        if let Ok(mut st) = lock.lock() {
            st.write_line("error", msg);
        }
    }
}

/// Runs before loading settings (which may quarantine a corrupt file) or opening
/// the writable database. Publish the complete snapshot with a directory rename.
pub fn backup_pre_v2_if_needed(
    db_path: &Path,
    settings_path: &Path,
    backups_dir: &Path,
    current_version: &str,
) -> Result<Option<PathBuf>, String> {
    use std::fs;
    let err = |e: std::io::Error| e.to_string();
    if !current_version.starts_with("2.") || !db_path.try_exists().map_err(err)? {
        return Ok(None);
    }
    let settings = match super::settings::read_bytes_with_retry(settings_path) {
        Ok(bytes) => Some(bytes),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        // SettingsStore runs on defaults and leaves an unreadable file alone. Only a library
        // that has never been opened by v2 needs the original settings before continuing.
        Err(e) if opened_by_v2(db_path) => {
            log_warn(&format!("[upgrade-backup] settings.json unreadable, already on v2: {e}"));
            return Ok(None);
        }
        Err(e) => return Err(format!("settings.json: {e}")),
    };
    let json = settings
        .as_deref()
        .and_then(|b| serde_json::from_slice::<serde_json::Value>(b).ok());
    let previous = json
        .as_ref()
        .and_then(|j| j.get("lastRunVersion"))
        .and_then(|v| v.as_str())
        .unwrap_or("unknown");
    if previous.starts_with("2.") {
        return Ok(None);
    }

    fs::create_dir_all(backups_dir).map_err(err)?;
    let staging = tempfile::Builder::new()
        .prefix(".pre-v2-")
        .tempdir_in(backups_dir)
        .map_err(err)?;
    let db = staging.path().join("Shiori.db");
    snapshot_sqlite_readonly(db_path, &db)?;
    {
        let conn =
            rusqlite::Connection::open_with_flags(&db, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
                .map_err(|e| e.to_string())?;
        let check: String = conn
            .query_row("PRAGMA quick_check(1)", [], |r| r.get(0))
            .map_err(|e| e.to_string())?;
        if check != "ok" {
            return Err(format!("SQLite quick_check: {check}"));
        }
    }
    if let Some(bytes) = &settings {
        let dest = staging.path().join("settings.json");
        fs::write(&dest, bytes).map_err(err)?;
        if fs::read(&dest).map_err(err)? != *bytes {
            return Err("settings.json verification failed".into());
        }
    }
    // A launch that fails after this point runs again with the same data. Keeping one more
    // copy each time would use up the disk space the user is trying to free.
    if let Some(same) = find_same_snapshot(backups_dir, staging.path()) {
        return Ok(Some(same));
    }
    let meta = format!(
        "previous_version={previous}\ncurrent_version={current_version}\ntimestamp={}\n",
        Local::now().to_rfc3339()
    );
    fs::write(staging.path().join("upgrade-info.txt"), meta).map_err(err)?;
    let mut dest = backups_dir.join("pre-v2");
    // Preserve earlier snapshots (including partial backups from older builds).
    if dest.try_exists().map_err(err)? {
        dest = backups_dir.join(format!("pre-v2-{}", uuid::Uuid::new_v4()));
    }
    fs::rename(staging.path(), &dest).map_err(err)?;
    log_lifecycle(&format!(
        "[upgrade-backup] saved verified snapshot to {}",
        dest.display()
    ));
    Ok(Some(dest))
}

/// `image_ocr` exists only after v2 has opened the library (v1.9.x never creates it).
fn opened_by_v2(db_path: &Path) -> bool {
    rusqlite::Connection::open_with_flags(db_path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
        .and_then(|conn| {
            conn.query_row(
                "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'image_ocr')",
                [],
                |r| r.get(0),
            )
        })
        .unwrap_or(false)
}

fn find_same_snapshot(backups_dir: &Path, staging: &Path) -> Option<PathBuf> {
    let same = |a: &Path, b: &Path| {
        super::move_captures::same_contents(a, b, &mut || false).unwrap_or(false)
    };
    std::fs::read_dir(backups_dir).ok()?.flatten().map(|e| e.path()).find(|dir| {
        let named = dir.file_name().and_then(|n| n.to_str()).is_some_and(|n| n.starts_with("pre-v2"));
        let (old, new) = (dir.join("settings.json"), staging.join("settings.json"));
        named
            && dir.join("upgrade-info.txt").is_file()
            && match (old.exists(), new.exists()) {
                (false, false) => true,
                (true, true) => same(&old, &new),
                _ => false,
            }
            && same(&dir.join("Shiori.db"), &staging.join("Shiori.db"))
    })
}

fn snapshot_sqlite_readonly(src_path: &Path, dst_path: &Path) -> Result<(), String> {
    use rusqlite::backup::Backup;
    use rusqlite::{Connection, OpenFlags};
    use std::time::Duration;

    let src = Connection::open_with_flags(
        src_path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .map_err(|e| format!("open src readonly: {e}"))?;
    let mut dst = Connection::open(dst_path).map_err(|e| format!("open dst: {e}"))?;
    let backup = Backup::new(&src, &mut dst).map_err(|e| format!("init backup: {e}"))?;
    // Bound lock contention without limiting the size of a healthy library.
    let mut stalls = 0;
    loop {
        use rusqlite::backup::StepResult;
        match backup.step(200).map_err(|e| format!("run backup: {e}"))? {
            StepResult::Done => return Ok(()),
            StepResult::More => stalls = 0,
            StepResult::Busy | StepResult::Locked if stalls < 100 => {
                stalls += 1;
                std::thread::sleep(Duration::from_millis(50));
            }
            _ => return Err("Shiori.db is busy. Close other instances of Shiori.".into()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rusqlite::Connection;

    #[test]
    fn logger_state_rotates_at_max_bytes_and_respects_verbose_flag() {
        let dir = tempfile::tempdir().unwrap();
        let log_path = dir.path().join("logs").join("main.log");
        let old_path = dir.path().join("logs").join("main.old.log");

        let (file, written) = LoggerState::open_or_rotate(&log_path, &old_path);
        let mut st = LoggerState {
            log_path: log_path.clone(),
            old_path: old_path.clone(),
            verbose: false,
            file,
            written,
        };
        st.write_line("info", "should-be-skipped");
        st.write_line("error", "visible-error");
        let content = std::fs::read_to_string(&log_path).unwrap();
        assert!(!content.contains("should-be-skipped"));
        assert!(content.contains("[error] visible-error"));

        // Force rotation when written >= MAX_LOG_BYTES
        st.written = MAX_LOG_BYTES;
        st.write_line("warn", "after-rotate");
        // Since actual file on disk < MAX_LOG_BYTES, open_or_rotate appends cleanly;
        // verify actual file-size rotation by writing > MAX_LOG_BYTES directly:
        drop(st.file.take());
        std::fs::write(&log_path, vec![b'x'; (MAX_LOG_BYTES as usize) + 16]).unwrap();
        let (f2, w2) = LoggerState::open_or_rotate(&log_path, &old_path);
        st.file = f2;
        st.written = w2;
        st.write_line("lifecycle", "fresh-log");
        assert!(old_path.is_file());
        let fresh = std::fs::read_to_string(&log_path).unwrap();
        assert!(fresh.contains("fresh-log"));
        assert!(fresh.len() < 200);
    }

    #[test]
    fn upgrade_preserves_wal_and_original_settings_and_retries_after_failure() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("Shiori.db");
        let settings = dir.path().join("settings.json");
        let backups = dir.path().join("backups");
        let run = || backup_pre_v2_if_needed(&db, &settings, &backups, "2.0.0");
        assert!(run().unwrap().is_none());
        let conn = Connection::open(&db).unwrap();
        conn.execute_batch("PRAGMA journal_mode=WAL; CREATE TABLE t(x); INSERT INTO t VALUES(42);")
            .unwrap();
        let raw = br#"{"lastRunVersion":"1.9.3", "custom":true}"#;
        std::fs::write(&settings, raw).unwrap();
        std::fs::write(&backups, b"blocked").unwrap();
        assert!(run().is_err());
        assert_eq!(std::fs::read(&settings).unwrap(), raw);
        std::fs::remove_file(&backups).unwrap();
        let snap = run().unwrap().unwrap();
        assert_eq!(std::fs::read(snap.join("settings.json")).unwrap(), raw);
        assert!(snap.join("upgrade-info.txt").is_file());
        let saved = Connection::open(snap.join("Shiori.db")).unwrap();
        assert_eq!(
            saved
                .query_row("SELECT x FROM t", [], |r| r.get::<_, i32>(0))
                .unwrap(),
            42
        );
        std::fs::write(&settings, r#"{"lastRunVersion":"2.0.0-alpha.0"}"#).unwrap();
        assert!(run().unwrap().is_none());
    }

    fn snapshots(backups: &Path) -> usize {
        std::fs::read_dir(backups).map_or(0, |d| d.count())
    }

    #[test]
    fn repeated_failed_launches_do_not_pile_up_identical_snapshots() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("Shiori.db");
        let settings = dir.path().join("settings.json");
        let backups = dir.path().join("backups");
        let run = || backup_pre_v2_if_needed(&db, &settings, &backups, "2.0.0");
        let conn = Connection::open(&db).unwrap();
        conn.execute_batch("PRAGMA journal_mode=WAL; CREATE TABLE t(x); INSERT INTO t VALUES(42);")
            .unwrap();
        std::fs::write(&settings, br#"{"lastRunVersion":"1.9.3"}"#).unwrap();
        let first = run().unwrap().unwrap();
        // Startup stopped later (disk full, locked database), so 1.9.3 is still recorded.
        assert_eq!(run().unwrap(), Some(first.clone()));
        assert_eq!(snapshots(&backups), 1);
        // The user went back to 1.9.3 and kept working. That state needs its own copy.
        conn.execute_batch("INSERT INTO t VALUES(43)").unwrap();
        assert_ne!(run().unwrap(), Some(first));
        assert_eq!(snapshots(&backups), 2);
    }

    #[test]
    fn unreadable_settings_do_not_block_a_library_already_on_v2() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("Shiori.db");
        let settings = dir.path().join("settings.json");
        let backups = dir.path().join("backups");
        let run = || backup_pre_v2_if_needed(&db, &settings, &backups, "2.0.0");
        std::fs::create_dir(&settings).unwrap(); // cannot be read as a file
        let conn = Connection::open(&db).unwrap();
        conn.execute_batch("CREATE TABLE images(id)").unwrap();
        assert!(run().is_err(), "a v1 library must not be migrated without its settings");
        conn.execute_batch("CREATE TABLE image_ocr(image_id)").unwrap();
        assert_eq!(run().unwrap(), None);
        assert_eq!(snapshots(&backups), 0);
    }

    #[test]
    fn invalid_source_or_unreadable_settings_never_publish_a_snapshot() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("Shiori.db");
        let settings = dir.path().join("settings.json");
        let backups = dir.path().join("backups");
        let run = || backup_pre_v2_if_needed(&db, &settings, &backups, "2.0.0");
        std::fs::write(&db, b"not sqlite").unwrap();
        assert!(run().is_err());
        assert!(!backups.join("pre-v2").exists());
        std::fs::remove_file(&db).unwrap();
        Connection::open(&db)
            .unwrap()
            .execute_batch("CREATE TABLE t(x)")
            .unwrap();
        std::fs::create_dir(&settings).unwrap();
        assert!(run().is_err());
        assert!(!backups.join("pre-v2").exists());
    }
}
