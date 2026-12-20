use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::db::ShioriDb;
use crate::system::paths::{normalized_path_key, AppPaths};
use crate::types::ImageQuery;

pub const MIN_AGE: Duration = Duration::from_secs(60 * 60);
pub const SWEEP_INTERVAL: Duration = Duration::from_secs(7 * 24 * 60 * 60);

fn marker_path(paths: &AppPaths) -> PathBuf {
    paths.data_dir.join(".orphan-sweep-last")
}

/// Pure interval check matching `app/src/main/capture/sweep-orphans.ts` (`isOrphanSweepDue`).
pub fn is_orphan_sweep_due(last_ms: Option<u64>, now_ms: u64, interval_ms: u64) -> bool {
    let Some(prev) = last_ms else {
        return true;
    };
    if prev > now_ms {
        return true;
    }
    now_ms - prev >= interval_ms
}

// Only Shiori-generated cache names are disposable. An old Electron
// profile may have used a folder below thumbnails for its originals.
pub(crate) fn is_generated_thumbnail(path: &Path) -> bool {
    let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
        return false;
    };
    let Some(stem) = name
        .strip_suffix("_t.jpg")
        .or_else(|| name.strip_suffix("_t.png"))
    else {
        return false;
    };
    let Some((stamp, id)) = stem.strip_prefix("cap_").and_then(|s| s.split_once('_')) else {
        return false;
    };
    stamp.parse::<u64>().is_ok() && uuid::Uuid::parse_str(id).is_ok()
}

/// Pure selection of orphan thumbnails matching `app/src/main/capture/sweep-orphans.ts` (`selectOrphans`).
/// Uses `normalized_path_key` so `\\?\` verbatim and standard paths always compare identically.
pub fn select_orphans(
    candidates: &[(PathBuf, SystemTime)],
    referenced_paths: &[PathBuf],
    now: SystemTime,
    min_age: Duration,
) -> Vec<PathBuf> {
    let referenced: HashSet<String> = referenced_paths
        .iter()
        .map(|p| normalized_path_key(p))
        .collect();

    let mut out = Vec::new();
    for (path, mtime) in candidates {
        if !is_generated_thumbnail(path) {
            continue;
        }
        if now.duration_since(*mtime).unwrap_or(Duration::ZERO) < min_age {
            continue;
        }
        if !referenced.contains(&normalized_path_key(path)) {
            out.push(path.clone());
        }
    }
    out
}

fn collect_cache_files(dir: &Path, out: &mut Vec<(PathBuf, SystemTime)>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        if ft.is_file() {
            if let Ok(mtime) = entry.metadata().and_then(|m| m.modified()) {
                out.push((path, mtime));
            }
        }
    }
}

/// Sweeps unreferenced thumbnail files older than 1 hour once every 7 days.
/// NEVER scans or deletes original capture files (`captures/`), and aborts if DB is empty.
/// Matches `app/src/main/capture/sweep-orphans.ts`.
pub fn sweep_orphan_thumbs_if_due(db: &ShioriDb) {
    let now_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0);
    let marker = marker_path(&db.paths);
    let last_ms = std::fs::read_to_string(&marker)
        .ok()
        .and_then(|raw| raw.trim().parse::<u64>().ok());
    if !is_orphan_sweep_due(last_ms, now_ms, SWEEP_INTERVAL.as_millis() as u64) {
        return;
    }

    // Safety valve: never sweep when DB is empty
    if db.count_images(&ImageQuery::default()).unwrap_or(0) == 0 {
        return;
    }

    let Ok(referenced_rows) = db.list_referenced_paths() else {
        return;
    };
    let mut referenced_paths = Vec::with_capacity(referenced_rows.len() * 2);
    for (fp, tp) in referenced_rows {
        referenced_paths.push(PathBuf::from(fp));
        if let Some(t) = tp {
            referenced_paths.push(PathBuf::from(t));
        }
    }

    if db.paths.thumbnails_dir.is_symlink() {
        return;
    }
    let mut candidates = Vec::new();
    collect_cache_files(&db.paths.thumbnails_dir, &mut candidates);

    let orphans = select_orphans(&candidates, &referenced_paths, SystemTime::now(), MIN_AGE);
    let mut removed = 0usize;
    for path in orphans {
        if std::fs::remove_file(&path).is_ok() {
            removed += 1;
        }
    }
    if removed > 0 {
        crate::system::diag_log::log_info(&format!(
            "[sweep] removed {removed} orphan thumbnail(s)"
        ));
    }
    let _ = std::fs::write(&marker, now_ms.to_string());
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cache_scan_never_descends_into_legacy_library() {
        let dir = tempfile::tempdir().unwrap();
        let nested = dir.path().join("library");
        std::fs::create_dir(&nested).unwrap();
        std::fs::write(
            nested.join("cap_101_00000000-0000-4000-8000-000000000002_t.jpg"),
            b"keep",
        )
        .unwrap();
        let mut files = vec![];
        collect_cache_files(dir.path(), &mut files);
        assert!(files.is_empty());
    }

    #[test]
    fn sweep_interval_checks_match_electron() {
        let week = SWEEP_INTERVAL.as_millis() as u64;
        assert!(is_orphan_sweep_due(None, week * 2, week));
        assert!(!is_orphan_sweep_due(Some(week * 2 - 1000), week * 2, week));
        assert!(is_orphan_sweep_due(Some(week), week * 2, week));
        // Clock rewind (future marker) -> due
        assert!(is_orphan_sweep_due(Some(week * 3), week * 2, week));
    }

    #[test]
    fn select_orphans_respects_verbatim_paths_age_and_media_exts() {
        let now = SystemTime::now();
        let old = now - Duration::from_secs(7200);
        let fresh = now - Duration::from_secs(60);

        let candidates = vec![
            (
                PathBuf::from("cap_101_00000000-0000-4000-8000-000000000002.png"),
                old,
            ),
            (PathBuf::from("cap_new.mp4"), old),
            (PathBuf::from("holiday_t.jpg"), old),
            (
                PathBuf::from(
                    r"\\?\C:\Shiori\thumbs\cap_100_00000000-0000-4000-8000-000000000001_t.jpg",
                ),
                old,
            ),
            (
                PathBuf::from(
                    r"C:\Shiori\thumbs\cap_101_00000000-0000-4000-8000-000000000002_t.jpg",
                ),
                old,
            ),
            (
                PathBuf::from(
                    r"C:\Shiori\thumbs\cap_102_00000000-0000-4000-8000-000000000003_t.jpg",
                ),
                fresh,
            ),
            (PathBuf::from(r"C:\Shiori\thumbs\memo.txt"), old),
        ];
        let referenced = vec![PathBuf::from(
            r"c:/Shiori/thumbs/./cap_100_00000000-0000-4000-8000-000000000001_t.jpg",
        )];
        let picked = select_orphans(&candidates, &referenced, now, MIN_AGE);
        assert_eq!(
            picked,
            vec![PathBuf::from(
                r"C:\Shiori\thumbs\cap_101_00000000-0000-4000-8000-000000000002_t.jpg"
            )]
        );
    }
}
