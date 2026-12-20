use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::time::Duration;

use rusqlite::backup::Backup;
use rusqlite::{Connection, OpenFlags};

use crate::types::Settings;

/// Converts a Windows verbatim path (`\\?\C:\...` or `\\?\UNC\server\share\...`) back to a
/// standard path when safe (< 260 UTF-16 chars) so external tools like `explorer.exe /select,`
/// and `ffmpeg.exe` work reliably.
pub fn strip_windows_verbatim(path: PathBuf) -> PathBuf {
    #[cfg(windows)]
    {
        let s = path.to_string_lossy();
        if let Some(rest) = s.strip_prefix(r"\\?\UNC\") {
            let unc = format!(r"\\{rest}");
            if unc.encode_utf16().count() < 260 {
                return PathBuf::from(unc);
            }
        } else if let Some(rest) = s.strip_prefix(r"\\?\") {
            if rest.encode_utf16().count() < 260 {
                return PathBuf::from(rest);
            }
        }
    }
    path
}

/// Pure lexical + verbatim-stripped comparison key for Windows/Unix path equality.
/// Used by orphan sweep and path guards so `\\?\C:\a\.\b` and `c:/a/b` always compare equal.
pub fn normalized_path_key(p: &Path) -> String {
    use std::path::Component;
    let stripped = strip_windows_verbatim(p.to_path_buf());
    let mut parts: Vec<String> = Vec::new();
    for comp in stripped.components() {
        match comp {
            Component::Prefix(pre) => parts.push(pre.as_os_str().to_string_lossy().to_string()),
            Component::RootDir => parts.push(String::new()),
            Component::CurDir => {}
            Component::ParentDir => {
                if parts.len() > 2 || (parts.len() == 2 && !parts[1].is_empty()) {
                    parts.pop();
                }
            }
            Component::Normal(seg) => parts.push(seg.to_string_lossy().to_string()),
        }
    }
    let joined = parts.join("\\");
    let trimmed = joined.trim_end_matches('\\');
    if cfg!(windows) {
        trimmed.to_lowercase()
    } else {
        trimmed.to_string()
    }
}

/// Matches `app/src/main/system/media-exts.ts` (`MAX_MEDIA_FILE_BYTES = 500 MiB`).
pub const MAX_MEDIA_FILE_BYTES: u64 = 500 * 1024 * 1024;

pub fn is_image_ext(path: &Path) -> bool {
    matches!(
        path.extension()
            .and_then(|s| s.to_str())
            .map(|s| s.to_ascii_lowercase())
            .as_deref(),
        Some("png" | "jpg" | "jpeg" | "webp" | "gif")
    )
}

pub fn is_video_ext(path: &Path) -> bool {
    matches!(
        path.extension()
            .and_then(|s| s.to_str())
            .map(|s| s.to_ascii_lowercase())
            .as_deref(),
        Some("webm" | "mp4")
    )
}

pub fn is_decodable_image_ext(path: &Path) -> bool {
    matches!(
        path.extension()
            .and_then(|s| s.to_str())
            .map(|s| s.to_ascii_lowercase())
            .as_deref(),
        Some("png" | "jpg" | "jpeg")
    )
}

/// Matches `app/src/main/system/media-exts.ts` (`MEDIA_CONTENT_TYPES`).
pub fn is_supported_media_ext(path: &Path) -> bool {
    is_image_ext(path) || is_video_ext(path)
}

pub fn capture_file_name(captured_at_ms: i64, ext_with_dot: &str) -> String {
    let ext = if ext_with_dot.starts_with('.') {
        ext_with_dot.to_string()
    } else {
        format!(".{ext_with_dot}")
    };
    format!("cap_{captured_at_ms}_{}{ext}", uuid::Uuid::new_v4())
}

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

    pub fn active_capture_dir(&self, settings: &Settings) -> PathBuf {
        // A cloned profile may point at production media outside Shiori-Dev.
        // Keep those roots readable, but never use them for new captures.
        if self.is_dev_isolated {
            if let Some(root) = settings.capture_root.as_deref() {
                if !self.is_owned_path(Path::new(root)) {
                    return self.captures_dir.clone();
                }
            }
        }
        settings
            .capture_root
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| self.captures_dir.clone())
    }

    pub fn capture_sub_dir_for(&self, settings: &Settings, captured_at_ms: i64) -> PathBuf {
        use chrono::{Local, TimeZone};
        let dt = Local
            .timestamp_millis_opt(captured_at_ms)
            .single()
            .unwrap_or_else(Local::now);
        let ym = dt.format("%Y-%m").to_string();
        self.active_capture_dir(settings).join(ym)
    }

    pub fn ensure_capture_sub_dir(
        &self,
        settings: &Settings,
        captured_at_ms: i64,
    ) -> Result<PathBuf, String> {
        let dir = self.capture_sub_dir_for(settings, captured_at_ms);
        std::fs::create_dir_all(&dir)
            .map_err(|e| format!("Failed to create capture subdir {}: {e}", dir.display()))?;
        Ok(dir)
    }

    /// Validates whether `dir` is safe as a custom capture root (`app/src/main/system/paths.ts:89-101`).
    pub fn capture_root_problem(&self, dir: &str) -> Option<&'static str> {
        let trimmed = dir.trim();
        if trimmed.is_empty() {
            return Some("not-absolute");
        }
        let p = Path::new(trimmed);
        if !p.is_absolute() {
            return Some("not-absolute");
        }
        // Reject filesystem roots like `C:\` or `\\server\share\`
        let target_key = normalized_path_key(p);
        let is_root = p.parent().is_none() || target_key.ends_with(':');
        if is_root {
            return Some("filesystem-root");
        }
        // Reject userData or any ancestor containing userData
        let user_data_key = normalized_path_key(&self.data_dir);
        if target_key == user_data_key
            || user_data_key.starts_with(&format!("{target_key}\\"))
        {
            return Some("contains-app-data");
        }
        // Never mix originals with replaceable application files.
        for name in ["extension", "thumbnails", "backups", "models", "logs", "pending-captures"] {
            let reserved = normalized_path_key(&self.data_dir.join(name));
            if target_key == reserved || target_key.starts_with(&format!("{reserved}\\")) {
                return Some("contains-app-data");
            }
        }
        // In release builds, reject capture root inside install directory (NSIS overwrites install tree)
        #[cfg(not(debug_assertions))]
        if let Ok(exe) = std::env::current_exe() {
            if let Some(install_dir) = exe.parent() {
                let install_key = normalized_path_key(install_dir);
                if target_key == install_key
                    || target_key.starts_with(&format!("{install_key}\\"))
                {
                    return Some("inside-install-dir");
                }
            }
        }
        None
    }

    /// All directories from which media and thumbnails are allowed to be served/opened.
    /// In dev-isolated mode, also allows read-only access to the production captures/thumbnails
    /// referenced by a cloned snapshot DB.
    pub fn allowed_media_bases(&self, settings: &Settings) -> Vec<PathBuf> {
        let mut raw = vec![self.captures_dir.clone(), self.thumbnails_dir.clone()];
        if let Some(ref root) = settings.capture_root {
            if !root.trim().is_empty() {
                raw.push(PathBuf::from(root));
            }
        }
        for prev in &settings.previous_capture_roots {
            if !prev.trim().is_empty() {
                raw.push(PathBuf::from(prev));
            }
        }
        if self.is_dev_isolated {
            raw.push(self.prod_data_dir.join("captures"));
            raw.push(self.prod_data_dir.join("thumbnails"));
        }

        let mut seen = HashSet::new();
        let mut out = Vec::new();
        for dir in raw {
            let key = normalize_path_key(&dir);
            if seen.insert(key) {
                out.push(dir);
            }
        }
        out
    }

    /// Canonicalizes existing directories in `allowed_bases` once so callers serving batches
    /// (media server, export, drag staging) do not re-canonicalize base folders per item.
    pub fn canonicalize_allowed_bases(&self, allowed_bases: &[PathBuf]) -> Vec<PathBuf> {
        allowed_bases
            .iter()
            .filter_map(|base| std::fs::canonicalize(base).ok())
            .collect()
    }

    /// Resolves `candidate` against pre-canonicalized base directories.
    pub fn resolve_safe_media_path_canonical(
        &self,
        candidate: &Path,
        canonical_bases: &[PathBuf],
    ) -> Option<PathBuf> {
        if !candidate.is_file() || !is_supported_media_ext(candidate) {
            return None;
        }
        let real_target = std::fs::canonicalize(candidate).ok()?;
        if !is_supported_media_ext(&real_target) {
            return None;
        }
        for real_base in canonical_bases {
            if real_target.starts_with(real_base) && real_target != *real_base {
                return Some(strip_windows_verbatim(real_target));
            }
        }
        None
    }

    /// Resolves `candidate` to its canonical real path ONLY if it exists, has a supported
    /// media extension, and resides strictly inside one of `allowed_bases`.
    pub fn resolve_safe_media_path(
        &self,
        candidate: &Path,
        allowed_bases: &[PathBuf],
    ) -> Option<PathBuf> {
        let canonical_bases = self.canonicalize_allowed_bases(allowed_bases);
        self.resolve_safe_media_path_canonical(candidate, &canonical_bases)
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
        target.starts_with(&base) && target != base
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

fn normalize_path_key(p: &Path) -> String {
    let s = p.to_string_lossy().replace('/', "\\");
    let trimmed = s.trim_end_matches('\\');
    if cfg!(windows) {
        trimmed.to_ascii_lowercase()
    } else {
        trimmed.to_string()
    }
}

fn paths_equal(a: &Path, b: &Path) -> bool {
    normalize_path_key(a) == normalize_path_key(b)
}

pub fn resolve_ffmpeg_path() -> PathBuf {
    let mut candidates = Vec::new();
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            candidates.push(dir.join("ffmpeg.exe"));
            candidates.push(dir.join("resources").join("ffmpeg.exe"));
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
    fn capture_root_rejects_managed_subdirectories() {
        let tmp = tempdir().unwrap();
        let paths = AppPaths::resolve_from(tmp.path(), false, None, false).unwrap();
        for name in ["extension", "thumbnails", "backups", "models", "logs", "pending-captures"] {
            let nested = paths.data_dir.join(name).join("画像");
            assert_eq!(paths.capture_root_problem(&nested.to_string_lossy()), Some("contains-app-data"));
        }
        assert_eq!(paths.capture_root_problem(&paths.captures_dir.to_string_lossy()), None);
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

        {
            let dev_conn = Connection::open(&paths.db_path).unwrap();
            dev_conn
                .execute(
                    "INSERT INTO images (id, filepath, captured_at) VALUES (2, 'C:\\b.png', 1700000001000)",
                    [],
                )
                .unwrap();
        }

        let prod_conn =
            Connection::open_with_flags(&prod_db, OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
        let prod_count: i64 = prod_conn
            .query_row("SELECT COUNT(*) FROM images", [], |r| r.get(0))
            .unwrap();
        assert_eq!(prod_count, 1);

        let dev_conn =
            Connection::open_with_flags(&paths.db_path, OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
        let dev_count: i64 = dev_conn
            .query_row("SELECT COUNT(*) FROM images", [], |r| r.get(0))
            .unwrap();
        assert_eq!(dev_count, 2);
    }

    #[test]
    fn cloned_custom_root_is_readable_but_not_a_write_destination() {
        let tmp = tempdir().unwrap();
        let mut paths = AppPaths::resolve_from(tmp.path(), true, None, false).unwrap();
        paths.ensure_initialized().unwrap();
        let root = tmp.path().join("custom");
        std::fs::create_dir(&root).unwrap();
        let settings = Settings {
            capture_root: Some(root.to_string_lossy().into_owned()),
            ..Settings::default()
        };
        assert!(paths.allowed_media_bases(&settings).contains(&root));
        assert_eq!(paths.active_capture_dir(&settings), paths.captures_dir);
        assert!(paths.ensure_capture_sub_dir(&settings, 0).unwrap().starts_with(&paths.captures_dir));
        assert_eq!(root.read_dir().unwrap().count(), 0);
        paths.is_dev_isolated = false;
        assert_eq!(paths.active_capture_dir(&settings), root);
    }

    #[test]
    fn safe_media_path_blocks_outside_files_and_non_media_exts() {
        let tmp = tempdir().unwrap();
        let mut paths = AppPaths::resolve_from(tmp.path(), true, None, false).unwrap();
        paths.ensure_initialized().unwrap();

        let valid = paths.captures_dir.join("ok.png");
        let dotdot_name = paths.captures_dir.join("..cache").join("ok2.png");
        let sibling = paths.data_dir.join("captures-evil").join("evil.png");
        let bad_ext = paths.captures_dir.join("secret.txt");
        let outside = tmp.path().join("outside.png");
        std::fs::create_dir_all(dotdot_name.parent().unwrap()).unwrap();
        std::fs::create_dir_all(sibling.parent().unwrap()).unwrap();
        std::fs::write(&valid, b"png").unwrap();
        std::fs::write(&dotdot_name, b"png").unwrap();
        std::fs::write(&sibling, b"png").unwrap();
        std::fs::write(&bad_ext, b"png").unwrap();
        std::fs::write(&outside, b"png").unwrap();

        let bases = paths.allowed_media_bases(&Settings::default());
        let resolved = paths.resolve_safe_media_path(&valid, &bases).unwrap();
        // On Windows, must not expose \\?\ verbatim prefix to explorer.exe / ffmpeg.exe
        assert!(!resolved.to_string_lossy().starts_with(r"\\?\"));
        assert!(paths.resolve_safe_media_path(&dotdot_name, &bases).is_some());
        assert!(paths.resolve_safe_media_path(&sibling, &bases).is_none());
        assert!(paths.resolve_safe_media_path(&paths.captures_dir, &bases).is_none());
        assert!(paths.resolve_safe_media_path(&bad_ext, &bases).is_none());
        assert!(paths.resolve_safe_media_path(&outside, &bases).is_none());
        assert_eq!(
            normalized_path_key(Path::new(r"\\?\C:\Shiori\thumbs\.\a.jpg")),
            normalized_path_key(Path::new(r"c:/Shiori/thumbs/a.jpg"))
        );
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

    #[test]
    fn nsis_hooks_checks_same_media_extensions_as_paths() {
        let nsh = include_str!("../../nsis/hooks.nsh");
        let mut checked: Vec<String> = nsh
            .lines()
            .filter_map(|line| {
                let trimmed = line.trim();
                let rest = trimmed.strip_prefix("StrCmp $R4 \"")?;
                let ext = rest.strip_suffix("\" found")?;
                Some(ext.to_string())
            })
            .collect();
        checked.sort();
        let expected = vec![
            ".gif", ".jpeg", ".jpg", ".mp4", ".png", ".webm", ".webp",
        ];
        assert_eq!(checked, expected);
        for ext in &expected {
            assert!(is_supported_media_ext(Path::new(&format!("sample{ext}"))));
        }
    }
}
