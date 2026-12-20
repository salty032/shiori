//! A completed capture is irreplaceable. Journal only files produced by this
//! instance and retry their DB transactions before the first library query.
use crate::db::{MediaEdits, ShioriDb};
use crate::system::diag_log::log_warn;
use crate::system::window::emit_or_queue_notice;
use crate::types::{ImageSource, Lang, Settings};
use crate::video::frames::{encode_frames, StoredFrame};
use std::{
    fs,
    path::{Path, PathBuf},
};

#[derive(serde::Serialize, serde::Deserialize)]
struct Pending {
    file: PathBuf,
    captured_at: i64,
    title: Option<String>,
    current_time: Option<f64>,
    url: Option<String>,
    width: i32,
    height: i32,
    duration: Option<f64>,
    fps: Option<f64>,
    frames: Option<String>,
}

impl Pending {
    fn insert(&self, db: &ShioriDb, thumb: Option<&str>) -> Result<i64, String> {
        db.insert_media_with_edits(
            &self.file.to_string_lossy(),
            self.captured_at,
            None,
            self.title.as_deref(),
            self.current_time,
            self.url.as_deref(),
            Some(self.width),
            Some(self.height),
            None,
            if self.duration.is_some() {
                "video"
            } else {
                "image"
            },
            self.duration,
            self.fps,
            thumb,
            ImageSource::Capture,
            MediaEdits {
                frame_data: self.frames.as_deref(),
                ..Default::default()
            },
        )
    }

    fn journal(&self, db: &ShioriDb) -> std::io::Result<PathBuf> {
        let dir = db.paths.data_dir.join("pending-captures");
        fs::create_dir_all(&dir)?;
        let path = dir.join(format!("{}.json", uuid::Uuid::new_v4()));
        let mut tmp = tempfile::NamedTempFile::new_in(&dir)?;
        serde_json::to_writer(&mut tmp, self)?;
        tmp.as_file().sync_all()?;
        tmp.persist_noclobber(&path).map_err(|e| e.error)?;
        Ok(path)
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn register(
    app: &tauri::AppHandle,
    lang: Lang,
    db: &ShioriDb,
    file: &Path,
    captured_at: i64,
    title: Option<&str>,
    current_time: Option<f64>,
    url: Option<&str>,
    width: i32,
    height: i32,
    duration: Option<f64>,
    fps: Option<f64>,
    thumb: Option<&str>,
    frames: Option<&[StoredFrame]>,
) -> Result<i64, String> {
    let pending = Pending {
        file: file.into(),
        captured_at,
        title: title.map(String::from),
        current_time,
        url: url.map(String::from),
        width,
        height,
        duration,
        fps,
        frames: frames.filter(|f| !f.is_empty()).map(encode_frames),
    };
    let journal = pending.journal(db);
    match pending.insert(db, thumb) {
        Ok(id) => {
            if let Ok(path) = journal {
                let _ = fs::remove_file(path);
            }
            Ok(id)
        }
        Err(err) => {
            let msg = match (lang, journal.is_ok()) {
                (Lang::Ja,true) => "原本は保存済みです。次回起動時にライブラリへの登録を再試行します。",
                (Lang::Ja,false) => "原本は保存済みですが、登録と再試行の記録に失敗しました。次のファイルを保管してください。",
                (Lang::En,true) => "Original saved. Shiori will retry adding it to the library on next launch.",
                (Lang::En,false) => "Could not register the capture or schedule a retry. Keep the original file below.",
            };
            emit_or_queue_notice(app, "error", &format!("{msg}\n{}", file.display()), true);
            Err(format!("{err} (original retained at {})", file.display()))
        }
    }
}

fn retry(db: &ShioriDb, settings: &Settings, path: &Path) -> Result<bool, String> {
    let bytes = fs::read(path).map_err(|e| e.to_string())?;
    let pending: Pending = serde_json::from_slice(&bytes).map_err(|e| e.to_string())?;
    let bases = db.paths.allowed_media_bases(settings);
    let resolved = db
        .paths
        .resolve_safe_media_path(&pending.file, &bases)
        .ok_or("original unavailable")?;
    if db.paths.is_dev_isolated && !db.paths.is_owned_path(&resolved) {
        return Err("outside dev profile".into());
    }
    // A process may have exited after the commit but before removing the journal.
    let exists = db.has_media_path(&pending.file.to_string_lossy())?;
    if !exists {
        pending.insert(db, None)?;
    }
    fs::remove_file(path).map_err(|e| e.to_string())?;
    Ok(!exists)
}

pub(crate) fn recover(db: &ShioriDb, settings: &Settings) -> (usize, usize) {
    let entries = match fs::read_dir(db.paths.data_dir.join("pending-captures")) {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return (0, 0),
        Err(_) => return (0, 1),
    };
    let (mut restored, mut failed) = (0, 0);
    for entry in entries {
        let Ok(entry) = entry else {
            failed += 1;
            continue;
        };
        let path = entry.path();
        if path.extension().is_none_or(|e| e != "json")
            || !entry.file_type().is_ok_and(|t| t.is_file())
            || path
                .file_stem()
                .and_then(|s| s.to_str())
                .and_then(|s| uuid::Uuid::parse_str(s).ok())
                .is_none()
        {
            continue;
        }
        match retry(db, settings, &path) {
            Ok(true) => restored += 1,
            Ok(false) => (),
            Err(e) => {
                log_warn(&format!("[recovery] {e}"));
                failed += 1;
            }
        }
    }
    (restored, failed)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn failed_frame_insert_rolls_back_and_retries_once() {
        let root = tempfile::tempdir().unwrap();
        let mut paths =
            crate::system::paths::AppPaths::resolve_from(root.path(), false, None, false).unwrap();
        paths.ensure_initialized().unwrap();
        let db = ShioriDb::open(paths.clone()).unwrap();
        let settings = Settings::default();
        let file = paths.captures_dir.join("cap_test.mp4");
        fs::create_dir_all(&paths.captures_dir).unwrap();
        fs::write(&file, b"original").unwrap();
        let p = Pending {
            file: file.clone(),
            captured_at: 42,
            title: Some("test".into()),
            current_time: None,
            url: None,
            width: 100,
            height: 100,
            duration: Some(1.),
            fps: Some(24.),
            frames: Some("[[0,0,1]]".into()),
        };
        let conn = rusqlite::Connection::open(paths.db_path).unwrap();
        conn.execute_batch("CREATE TRIGGER fail BEFORE INSERT ON video_frames BEGIN SELECT RAISE(ABORT, 'full'); END;").unwrap();
        p.journal(&db).unwrap();
        assert!(p.insert(&db, None).is_err());
        assert!(!db.has_media_path(&file.to_string_lossy()).unwrap());
        assert_eq!(recover(&db, &settings), (0, 1));
        assert_eq!(fs::read(file).unwrap(), b"original");
        conn.execute_batch("DROP TRIGGER fail").unwrap();
        assert_eq!(recover(&db, &settings), (1, 0));
        p.journal(&db).unwrap();
        assert_eq!(recover(&db, &settings), (0, 0));
        let rows = db.list_image_paths().unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(db.get_video_frames(rows[0].0).unwrap().len(), 1);
    }
}
