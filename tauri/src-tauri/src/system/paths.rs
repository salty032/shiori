use std::path::{Path, PathBuf};
use std::time::Duration;

use rusqlite::backup::Backup;
use rusqlite::{Connection, OpenFlags};

/// Resolved runtime paths for Shiori.
///
/// Safety rule:
/// - Release builds use `%APPDATA%\Shiori` (100% compatible with Electron v1.9.x).
/// - Debug builds default to `%APPDATA%\Shiori-Dev` so development and tests NEVER mutate
///   the user's production `%APPDATA%\Shiori\Shiori.db` or `settings.json`.
/// - On the first debug launch, if `Shiori-Dev\Shiori.db` does not exist yet and the
///   production `Shiori\Shiori.db` exists, we take an atomic read-only SQLite backup
///   snapshot into `Shiori-Dev` so the real library can be exercised safely.
#[derive(Debug, Clone)]
pub struct AppPaths {
    pub data_dir: PathBuf,
    pub prod_data_dir: PathBuf,
    pub db_path: PathBuf,
    pub settings_path: PathBuf,
    pub captures_dir: PathBuf,
    pub thumbnails_dir: PathBuf,
    pub models_dir: PathBuf,
    pub backups_dir: PathBuf,
    pub is_dev_isolated: bool,
    pub cloned_from_prod: bool,
}

impl AppPaths {
    pub fn resolve_default() -> Result<Self, String> {
        let appdata = std::env::var("APPDATA")
            .map(PathBuf::from)
            .unwrap_or_else(|_| PathBuf::from("."));
        let override_dir = std::env::var("SHIORI_DATA_DIR")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .map(PathBuf::from);
        let allow_prod = std::env::var("SHIORI_ALLOW_PROD_DATA").as_deref() == Ok("1");
        Self::resolve_from(&appdata, cfg!(debug_assertions), override_dir, allow_prod)
    }

    pub fn resolve_from(
        appdata_root: &Path,
        is_debug: bool,
        override_dir: Option<PathBuf>,
        allow_prod_in_debug: bool,
    ) -> Result<Self, String> {
        let prod_data_dir = appdata_root.join("Shiori");
        let data_dir = match override_dir {
            Some(dir) => dir,
            None if is_debug => appdata_root.join("Shiori-Dev"),
            None => prod_data_dir.clone(),
        };

        if is_debug && !allow_prod_in_debug && paths_equal(&data_dir, &prod_data_dir) {
            return Err(format!(
                "Refusing to open production data directory ({}) in debug build without SHIORI_ALLOW_PROD_DATA=1",
                prod_data_dir.display()
            ));
        }

        let is_dev_isolated = is_debug && !paths_equal(&data_dir, &prod_data_dir);
        let db_path = data_dir.join("Shiori.db");
        let settings_path = data_dir.join("settings.json");
        let captures_dir = data_dir.join("captures");
        let thumbnails_dir = data_dir.join("thumbnails");
        let models_dir = data_dir.join("models");
        let backups_dir = data_dir.join("backups");

        Ok(Self {
            data_dir,
            prod_data_dir,
            db_path,
            settings_path,
            captures_dir,
            thumbnails_dir,
            models_dir,
            backups_dir,
            is_dev_isolated,
            cloned_from_prod: false,
        })
    }

    /// Creates the data directory and, when running in dev-isolated mode on first run,
    /// snapshots the production `Shiori.db` (via read-only SQLite online backup) and
    /// `settings.json` into `data_dir` without touching the production files.
    pub fn ensure_initialized(&mut self) -> Result<(), String> {
        std::fs::create_dir_all(&self.data_dir)
            .map_err(|e| format!("Failed to create data dir {}: {e}", self.data_dir.display()))?;
        std::fs::create_dir_all(&self.captures_dir).map_err(|e| {
            format!(
                "Failed to create captures dir {}: {e}",
                self.captures_dir.display()
            )
        })?;
        std::fs::create_dir_all(&self.thumbnails_dir).map_err(|e| {
            format!(
                "Failed to create thumbnails dir {}: {e}",
                self.thumbnails_dir.display()
            )
        })?;

        if self.is_dev_isolated {
            let prod_db = self.prod_data_dir.join("Shiori.db");
            if !self.db_path.exists() && prod_db.is_file() {
                snapshot_sqlite_readonly(&prod_db, &self.db_path)?;
                self.cloned_from_prod = true;
            }
            let prod_settings = self.prod_data_dir.join("settings.json");
            if !self.settings_path.exists() && prod_settings.is_file() {
                let _ = std::fs::copy(&prod_settings, &self.settings_path);
            }
        }

        Ok(())
    }

    /// Returns true if `path` resides strictly inside this instance's `data_dir`.
    /// In dev-isolated mode, destructive file operations (like deleting captures) MUST
    /// check this guard so production media referenced by a cloned dev DB is never deleted.
    pub fn is_owned_path(&self, path: &Path) -> bool {
        let Ok(base) = std::fs::canonicalize(&self.data_dir) else {
            return false;
        };
        let Ok(target) = std::fs::canonicalize(path) else {
            return false;
        };
        target.starts_with(&base)
    }
}

/// Copies a SQLite database safely using SQLite's online backup API from a read-only
/// connection. Safe even when the source DB is in WAL mode or currently open.
pub fn snapshot_sqlite_readonly(src: &Path, dst: &Path) -> Result<(), String> {
    let src_conn = Connection::open_with_flags(
        src,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .map_err(|e| format!("Failed to open source DB read-only ({}): {e}", src.display()))?;
    let _ = src_conn.busy_timeout(Duration::from_secs(3));

    let tmp_dst = dst.with_extension("db.tmp");
    if tmp_dst.exists() {
        let _ = std::fs::remove_file(&tmp_dst);
    }

    {
        let mut dst_conn = Connection::open(&tmp_dst)
            .map_err(|e| format!("Failed to create snapshot DB ({}): {e}", tmp_dst.display()))?;
        let backup = Backup::new(&src_conn, &mut dst_conn)
            .map_err(|e| format!("Failed to start SQLite backup: {e}"))?;
        backup
            .run_to_completion(100, Duration::from_millis(5), None)
            .map_err(|e| format!("SQLite backup failed: {e}"))?;
    }

    std::fs::rename(&tmp_dst, dst)
        .map_err(|e| format!("Failed to finalize snapshot DB ({}): {e}", dst.display()))?;
    Ok(())
}

fn paths_equal(a: &Path, b: &Path) -> bool {
    let norm = |p: &Path| {
        let s = p.to_string_lossy().replace('/', "\\");
        let trimmed = s.trim_end_matches('\\');
        if cfg!(windows) {
            trimmed.to_ascii_lowercase()
        } else {
            trimmed.to_string()
        }
    };
    norm(a) == norm(b)
}

pub fn resolve_ffmpeg_path() -> PathBuf {
    let mut candidates = Vec::new();
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            candidates.push(dir.join("ffmpeg.exe"));
            candidates.push(dir.join("resources").join("ffmpeg.exe"));
            // Dev workspace fallback: tauri/src-tauri/target/debug -> ../../.. -> app/resources/ffmpeg.exe
            if let Some(root) = dir
                .parent()
                .and_then(Path::parent)
                .and_then(Path::parent)
                .and_then(Path::parent)
            {
                candidates.push(root.join("app").join("resources").join("ffmpeg.exe"));
            }
        }
    }
    if let Ok(cwd) = std::env::current_dir() {
        candidates.push(cwd.join("app").join("resources").join("ffmpeg.exe"));
        if let Some(parent) = cwd.parent() {
            candidates.push(parent.join("app").join("resources").join("ffmpeg.exe"));
        }
    }
    for c in candidates {
        if c.is_file() {
            return c;
        }
    }
    PathBuf::from("ffmpeg.exe")
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn debug_build_defaults_to_shiori_dev() {
        let tmp = tempdir().unwrap();
        let paths = AppPaths::resolve_from(tmp.path(), true, None, false).unwrap();
        assert!(paths.is_dev_isolated);
        assert_eq!(paths.data_dir, tmp.path().join("Shiori-Dev"));
        assert_eq!(paths.prod_data_dir, tmp.path().join("Shiori"));
    }

    #[test]
    fn release_build_defaults_to_shiori_prod() {
        let tmp = tempdir().unwrap();
        let paths = AppPaths::resolve_from(tmp.path(), false, None, false).unwrap();
        assert!(!paths.is_dev_isolated);
        assert_eq!(paths.data_dir, tmp.path().join("Shiori"));
    }

    #[test]
    fn debug_build_refuses_prod_override_without_opt_in() {
        let tmp = tempdir().unwrap();
        let prod = tmp.path().join("Shiori");
        let err = AppPaths::resolve_from(tmp.path(), true, Some(prod.clone()), false)
            .expect_err("must block prod path in debug");
        assert!(err.contains("Refusing to open production data directory"));

        let ok = AppPaths::resolve_from(tmp.path(), true, Some(prod), true).unwrap();
        assert!(!ok.is_dev_isolated);
    }

    #[test]
    fn dev_init_clones_prod_db_without_modifying_source() {
        let tmp = tempdir().unwrap();
        let prod_dir = tmp.path().join("Shiori");
        std::fs::create_dir_all(&prod_dir).unwrap();
        let prod_db = prod_dir.join("Shiori.db");

        {
            let conn = Connection::open(&prod_db).unwrap();
            conn.execute_batch(
                "CREATE TABLE images (id INTEGER PRIMARY KEY, filepath TEXT NOT NULL, captured_at INTEGER NOT NULL);
                 INSERT INTO images (id, filepath, captured_at) VALUES (1, 'C:\\a.png', 1700000000000);",
            )
            .unwrap();
        }
        std::fs::write(prod_dir.join("settings.json"), r#"{"language":"en"}"#).unwrap();

        let mut paths = AppPaths::resolve_from(tmp.path(), true, None, false).unwrap();
        paths.ensure_initialized().unwrap();
        assert!(paths.cloned_from_prod);
        assert!(paths.db_path.is_file());
        assert!(paths.settings_path.is_file());

        // Mutating the dev snapshot must not affect the production DB
        {
            let dev_conn = Connection::open(&paths.db_path).unwrap();
            dev_conn
                .execute(
                    "INSERT INTO images (id, filepath, captured_at) VALUES (2, 'C:\\b.png', 1700000001000)",
                    [],
                )
                .unwrap();
        }

        let prod_conn = Connection::open_with_flags(&prod_db, OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
        let prod_count: i64 = prod_conn
            .query_row("SELECT COUNT(*) FROM images", [], |r| r.get(0))
            .unwrap();
        assert_eq!(prod_count, 1);

        let dev_conn = Connection::open_with_flags(&paths.db_path, OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
        let dev_count: i64 = dev_conn
            .query_row("SELECT COUNT(*) FROM images", [], |r| r.get(0))
            .unwrap();
        assert_eq!(dev_count, 2);
    }

    #[test]
    fn owned_path_distinguishes_dev_and_prod_files() {
        let tmp = tempdir().unwrap();
        let prod_file = tmp.path().join("Shiori").join("captures").join("prod.png");
        std::fs::create_dir_all(prod_file.parent().unwrap()).unwrap();
        std::fs::write(&prod_file, b"prod").unwrap();

        let mut paths = AppPaths::resolve_from(tmp.path(), true, None, false).unwrap();
        paths.ensure_initialized().unwrap();

        let dev_file = paths.captures_dir.join("dev.png");
        std::fs::write(&dev_file, b"dev").unwrap();

        assert!(paths.is_owned_path(&dev_file));
        assert!(!paths.is_owned_path(&prod_file));
    }
}
