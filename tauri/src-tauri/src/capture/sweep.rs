use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::db::ShioriDb;
use crate::system::paths::{is_supported_media_ext, AppPaths};
use crate::types::ImageQuery;

const MIN_AGE: Duration = Duration::from_secs(60 * 60);
const SWEEP_INTERVAL: Duration = Duration::from_secs(7 * 24 * 60 * 60);

fn marker_path(paths: &AppPaths) -> PathBuf {
    paths.data_dir.join(".orphan-sweep-last")
}

fn path_key(p: &Path) -> String {
    let resolved = std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
    let s = resolved.to_string_lossy().replace('/', "\\");
    if cfg!(windows) {
        s.to_ascii_lowercase()
    } else {
        s
    }
}

fn collect_files_recursive(dir: &Path, out: &mut Vec<(PathBuf, SystemTime)>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        if ft.is_dir() {
            collect_files_recursive(&path, out);
        } else if ft.is_file() {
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
    if let Ok(raw) = std::fs::read_to_string(&marker) {
        if let Ok(last_ms) = raw.trim().parse::<u64>() {
            if last_ms <= now_ms && now_ms.saturating_sub(last_ms) < SWEEP_INTERVAL.as_millis() as u64
            {
                return;
            }
        }
    }

    // Safety valve: never sweep when DB is empty
    if db.count_images(&ImageQuery::default()).unwrap_or(0) == 0 {
        return;
    }

    let Ok(referenced_rows) = db.list_referenced_paths() else {
        return;
    };
    let mut referenced = HashSet::new();
    for (fp, tp) in referenced_rows {
        referenced.insert(path_key(Path::new(&fp)));
        if let Some(t) = tp {
            referenced.insert(path_key(Path::new(&t)));
        }
    }

    let mut candidates = Vec::new();
    collect_files_recursive(&db.paths.thumbnails_dir, &mut candidates);

    let now = SystemTime::now();
    let mut removed = 0usize;
    for (path, mtime) in candidates {
        if !is_supported_media_ext(&path) {
            continue;
        }
        if now.duration_since(mtime).unwrap_or(Duration::ZERO) < MIN_AGE {
            continue;
        }
        if !referenced.contains(&path_key(&path)) && std::fs::remove_file(&path).is_ok() {
            removed += 1;
        }
    }
    if removed > 0 {
        eprintln!("[sweep] removed {removed} orphan thumbnail(s)");
    }
    let _ = std::fs::write(&marker, now_ms.to_string());
}
