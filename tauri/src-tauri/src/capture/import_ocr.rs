use std::path::Path;
use std::time::Duration;

use tauri::{AppHandle, Emitter, Manager};
use tokio::sync::mpsc;

use crate::commands::AppState;
use crate::db::ShioriDb;
use crate::system::window::is_quitting;
use crate::types::Settings;

struct ImportOcr(mpsc::UnboundedSender<(AppHandle, i64)>);

pub(super) fn enqueue(app: &AppHandle, id: i64) {
    let _ = app.state::<ImportOcr>().0.send((app.clone(), id));
}

// Queue IDs only, so a folder drop never decodes all its images at once.
// Any unfinished work is picked up by the next startup scan.
pub(crate) fn start(app: &AppHandle) {
    let (tx, mut rx) = mpsc::unbounded_channel();
    app.manage(ImportOcr(tx));
    tauri::async_runtime::spawn(async move {
        while let Some((app, id)) = rx.recv().await {
            let state = app.state::<AppState>();
            while state.recorder.is_in_progress() && !is_quitting() {
                tokio::time::sleep(Duration::from_millis(500)).await;
            }
            if is_quitting() {
                break;
            }
            let db = state.db.clone();
            let settings = state.settings.get();
            let result = tauri::async_runtime::spawn_blocking(move || {
                index_image(&db, &settings, id, crate::win32::ocr::recognize_image_file)
            })
            .await;
            match result {
                Ok(Ok(true)) => {
                    let _ = app.emit("shiori://import-ocr-indexed", ());
                }
                Ok(Ok(false)) => {}
                Ok(Err(err)) if err.starts_with("Windows OCR engine unavailable:") => {
                    crate::system::diag_log::log_warn(&err);
                    break;
                }
                Ok(Err(err)) => {
                    crate::system::diag_log::log_warn(&format!("[ocr] import {id}: {err}"))
                }
                Err(err) => crate::system::diag_log::log_warn(&format!("[ocr] worker: {err}")),
            }
            tokio::time::sleep(Duration::from_millis(80)).await;
        }
    });
}

fn index_image(
    db: &ShioriDb,
    settings: &Settings,
    id: i64,
    recognize: impl FnOnce(&Path) -> Result<String, String>,
) -> Result<bool, String> {
    if db.get_image_ocr(id)?.is_some() {
        return Ok(false);
    }
    // The user may have moved the library or deleted this item since import.
    let bases = db.paths.allowed_media_bases(settings);
    let Some(path) = db.resolve_media_path(id, "media", &bases) else {
        return Ok(false);
    };
    let text = recognize(&path)?;
    db.set_image_ocr(id, &text)?;
    Ok(!text.trim().is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::system::paths::AppPaths;
    use crate::types::{ImageQuery, ImageSource};

    #[test]
    fn imported_text_is_searchable_without_restart_and_errors_remain_retryable() {
        let dir = tempfile::tempdir().unwrap();
        let paths = AppPaths::resolve_from(dir.path(), true, None, false).unwrap();
        std::fs::create_dir_all(&paths.captures_dir).unwrap();
        let path = paths.captures_dir.join("import.png");
        std::fs::write(&path, "fixture").unwrap();
        let db = ShioriDb::open(paths).unwrap();
        let settings = Settings::default();
        let id = db
            .insert_media_full(
                &path.to_string_lossy(),
                123,
                None,
                None,
                None,
                None,
                None,
                None,
                None,
                "image",
                None,
                None,
                None,
                ImageSource::Import,
            )
            .unwrap();
        assert!(index_image(&db, &settings, id, |_| Err("decode".into())).is_err());
        assert_eq!(db.get_image_ocr(id).unwrap(), None);
        assert!(index_image(&db, &settings, id, |_| Ok("subtitle".into())).unwrap());
        let hits = db
            .list_all_images(&ImageQuery {
                search: Some("subtitle".into()),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].id.0, id);
        assert!(!index_image(&db, &settings, id, |_| panic!("already indexed")).unwrap());
    }
}
