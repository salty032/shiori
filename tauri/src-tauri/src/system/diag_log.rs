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
        log_error(&format!(
            "[panic] thread={thread_name} at {loc}: {payload}"
        ));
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

/// Saves a one-time pre-v2 safety snapshot of `Shiori.db` (via read-only SQLite online backup so
/// WAL transactions are consolidated into a clean standalone file) and `settings.json` into
/// `<backups_dir>/pre-v2/` before v2 opens the database for the first time.
///
/// Triggers when:
/// - `current_version` is v2 (`2.*`), AND
/// - `db_path` already exists, AND
/// - `<backups_dir>/pre-v2/Shiori.db` does NOT already exist, AND
/// - `previous_run_version` is either a non-v2 version (`1.*`) or `None` (pre-v1.x DB).
///
/// Never blocks startup on failure; returns `Some(backup_dir)` if a new snapshot was created.
pub fn backup_pre_v2_if_needed(
    db_path: &Path,
    settings_path: &Path,
    backups_dir: &Path,
    previous_run_version: Option<&str>,
    current_version: &str,
) -> Option<PathBuf> {
    if !current_version.starts_with("2.") {
        return None;
    }
    if !db_path.is_file() {
        return None;
    }
    if let Some(prev) = previous_run_version {
        if prev.starts_with("2.") {
            return None;
        }
    }

    let snap_dir = backups_dir.join("pre-v2");
    let snap_db = snap_dir.join("Shiori.db");
    if snap_db.is_file() {
        return None;
    }

    if let Err(err) = std::fs::create_dir_all(&snap_dir) {
        log_warn(&format!(
            "[upgrade-backup] failed to create {}: {err}",
            snap_dir.display()
        ));
        return None;
    }

    // Snapshot Shiori.db via SQLite online backup (read-only source, atomic temp destination)
    let tmp_db = snap_dir.join("Shiori.db.tmp");
    let _ = std::fs::remove_file(&tmp_db);
    let db_ok = snapshot_sqlite_readonly(db_path, &tmp_db)
        .and_then(|_| std::fs::rename(&tmp_db, &snap_db).map_err(|e| e.to_string()));
    if let Err(err) = db_ok {
        let _ = std::fs::remove_file(&tmp_db);
        // Fallback: plain file copy if DB was unreadable to SQLite (e.g. corrupt v1 DB)
        if let Err(copy_err) = std::fs::copy(db_path, &snap_db) {
            log_warn(&format!(
                "[upgrade-backup] failed to snapshot Shiori.db ({err}; copy fallback: {copy_err})"
            ));
            return None;
        }
    }

    if settings_path.is_file() {
        let _ = std::fs::copy(settings_path, snap_dir.join("settings.json"));
    }
    let meta = format!(
        "previous_version={}\ncurrent_version={current_version}\ntimestamp={}\n",
        previous_run_version.unwrap_or("unknown"),
        Local::now().to_rfc3339()
    );
    let _ = std::fs::write(snap_dir.join("upgrade-info.txt"), meta);

    log_lifecycle(&format!(
        "[upgrade-backup] saved pre-v2 safety snapshot to {}",
        snap_dir.display()
    ));
    Some(snap_dir)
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
    backup
        .run_to_completion(200, Duration::from_millis(5), None)
        .map_err(|e| format!("run backup: {e}"))?;
    Ok(())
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
    fn backup_pre_v2_snapshots_once_for_v1_upgrade_and_skips_v2() {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("Shiori.db");
        let settings_path = dir.path().join("settings.json");
        let backups_dir = dir.path().join("backups");

        let conn = Connection::open(&db_path).unwrap();
        conn.execute_batch("CREATE TABLE t (x INTEGER); INSERT INTO t VALUES (42);")
            .unwrap();
        drop(conn);
        std::fs::write(&settings_path, r#"{"lastRunVersion":"1.9.3"}"#).unwrap();

        // v2 -> v2 must NOT create a snapshot
        assert!(backup_pre_v2_if_needed(
            &db_path,
            &settings_path,
            &backups_dir,
            Some("2.0.0-alpha.0"),
            "2.0.0"
        )
        .is_none());

        // v1.9.3 -> v2.0.0-alpha.0 MUST create snapshot
        let created = backup_pre_v2_if_needed(
            &db_path,
            &settings_path,
            &backups_dir,
            Some("1.9.3"),
            "2.0.0-alpha.0",
        )
        .expect("should create pre-v2 snapshot");
        assert!(created.join("Shiori.db").is_file());
        assert!(created.join("settings.json").is_file());
        assert!(created.join("upgrade-info.txt").is_file());

        // Verify copied DB is valid and contains the data
        let snap_conn = Connection::open(created.join("Shiori.db")).unwrap();
        let val: i64 = snap_conn
            .query_row("SELECT x FROM t", [], |r| r.get(0))
            .unwrap();
        assert_eq!(val, 42);

        // Second call is idempotent (already exists -> None)
        assert!(backup_pre_v2_if_needed(
            &db_path,
            &settings_path,
            &backups_dir,
            Some("1.9.3"),
            "2.0.0-alpha.0",
        )
        .is_none());
    }
}
