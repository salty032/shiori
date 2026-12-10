use std::path::Path;

use crate::db::ShioriDb;
use crate::system::paths::AppPaths;
use crate::types::{JsInt, Settings, StorageInfo};

fn file_bytes(path: &Path) -> u64 {
    std::fs::metadata(path).map(|m| m.len()).unwrap_or(0)
}

fn dir_bytes(dir: &Path) -> u64 {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return 0;
    };
    let mut total: u64 = 0;
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        if ft.is_dir() {
            total = total.saturating_add(dir_bytes(&path));
        } else if ft.is_file() {
            total = total.saturating_add(entry.metadata().map(|m| m.len()).unwrap_or(0));
        }
    }
    total
}

pub fn collect_storage_info(
    paths: &AppPaths,
    settings: &Settings,
    db: &ShioriDb,
) -> Result<StorageInfo, String> {
    let capture_dir = paths.active_capture_dir(settings);
    let capture_bytes = dir_bytes(&capture_dir);
    let thumbnail_bytes = dir_bytes(&paths.thumbnails_dir);
    let model_bytes = dir_bytes(&paths.models_dir);

    let db_str = paths.db_path.to_string_lossy();
    let wal_path = Path::new(&format!("{db_str}-wal")).to_path_buf();
    let shm_path = Path::new(&format!("{db_str}-shm")).to_path_buf();
    let db_bytes = file_bytes(&paths.db_path)
        .saturating_add(file_bytes(&wal_path))
        .saturating_add(file_bytes(&shm_path));

    let (image_count, video_count) = db.count_by_media_type()?;

    Ok(StorageInfo {
        capture_dir: capture_dir.to_string_lossy().to_string(),
        capture_bytes: JsInt(capture_bytes.min(i64::MAX as u64) as i64),
        thumbnail_bytes: JsInt(thumbnail_bytes.min(i64::MAX as u64) as i64),
        db_bytes: JsInt(db_bytes.min(i64::MAX as u64) as i64),
        model_bytes: JsInt(model_bytes.min(i64::MAX as u64) as i64),
        image_count,
        video_count,
    })
}
