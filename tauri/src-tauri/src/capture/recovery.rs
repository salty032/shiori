//! Retry library registration of completed captures. Older builds also
//! journaled raw recording parts; honor those existing entries only.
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
pub(crate) struct Pending {
    pub(crate) file: PathBuf,
    pub(crate) captured_at: i64,
    pub(crate) title: Option<String>,
    pub(crate) current_time: Option<f64>,
    pub(crate) url: Option<String>,
    pub(crate) width: i32,
    pub(crate) height: i32,
    pub(crate) duration: Option<f64>,
    pub(crate) fps: Option<f64>,
    pub(crate) frames: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) recording: Option<RecordingParts>,
}

impl Pending {
    /// The capture span excludes the final picture's display time. Keep it only
    /// as a fallback if the completed recording cannot be probed.
    pub(crate) fn read_file_duration(&mut self, ffmpeg: &Path) {
        if self.duration.is_some() {
            if let Some(seconds) = crate::video::ffmpeg::get_video_duration(ffmpeg, &self.file) {
                self.duration = Some(seconds);
            }
        }
    }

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

    pub(crate) fn journal(&self, db: &ShioriDb) -> std::io::Result<PathBuf> {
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
        recording: None,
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
    pending.commit(app, lang, db, thumb, journal)
}

impl Pending {
    pub(crate) fn commit(
        &self,
        app: &tauri::AppHandle,
        lang: Lang,
        db: &ShioriDb,
        thumb: Option<&str>,
        journal: std::io::Result<PathBuf>,
    ) -> Result<i64, String> {
        let file = &self.file;
        match self.insert(db, thumb) {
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
}

// Only UUID-derived inputs inside this profile can be used for a retry.
#[derive(serde::Serialize, serde::Deserialize)]
pub(crate) struct RecordingParts {
    pub id: String,
    pub held: bool,
    pub audio: Option<(u32, u16)>,
}

impl Pending {
    pub(crate) fn publish_for_registration(
        &mut self,
        db: &ShioriDb,
        ffmpeg: &Path,
    ) -> Result<(bool, std::io::Result<PathBuf>), String> {
        let muxed = self.publish(db, ffmpeg, false)?;
        self.recording = None;
        Ok((muxed, self.journal(db)))
    }

    fn publish(
        &self,
        db: &ShioriDb,
        ffmpeg: &Path,
        retry: bool,
    ) -> Result<bool, String> {
        let parts = self.recording.as_ref().ok_or("no recording")?;
        let id = uuid::Uuid::parse_str(&parts.id).map_err(|e| e.to_string())?;
        let dir = db.paths.data_dir.join("pending-recordings");
        if !db.paths.is_owned_path(&dir) {
            return Err("recording folder unavailable".into());
        }
        let ext = match self.file.extension().and_then(|s| s.to_str()) {
            Some("mp4") => "mp4",
            Some("webm") => "webm",
            _ => return Err("invalid recording format".into()),
        };
        let raw = dir.join(format!(
            "{id}.{}",
            if ext == "mp4" { "mkv" } else { "webm" }
        ));
        let pcm = raw.with_extension("pcm");
        let held = raw.with_extension("hold.mkv");
        let video = if parts.held { &held } else { &raw };
        let regular = |p: &Path| fs::symlink_metadata(p).is_ok_and(|m| m.is_file() && m.len() > 0);
        if !regular(video) || (parts.audio.is_some() && !regular(&pcm)) {
            return Err("recording inputs unavailable".into());
        }
        if (parts.audio.is_some() || ext == "mp4") && !ffmpeg.is_file() {
            return Err("FFmpeg unavailable".into());
        }
        let audio = parts.audio.map(|(rate, channels)| (pcm.as_path(), rate, channels));
        let input = if ext == "webm" { ClipInput::ReadyWebm } else { ClipInput::Stream };
        let muxed = publish_clip(ffmpeg, video, audio, &self.file, input, retry)?;
        for path in [raw, pcm, held] {
            let _ = fs::remove_file(path);
        }
        Ok(muxed)
    }
}

/// A finalized VP8 file can be copied. A replay ring still needs a seek index,
/// even for silent WebM. Both writers publish only a complete, flushed file.
pub(crate) enum ClipInput {
    ReadyWebm,
    Stream,
}

pub(crate) fn publish_clip(
    ffmpeg: &Path,
    video: &Path,
    audio: Option<(&Path, u32, u16)>,
    file: &Path,
    input: ClipInput,
    retry: bool,
) -> Result<bool, String> {
    use crate::video::ffmpeg::{mux_video_and_pcm_audio, remux_video_only};
    let ext = match file.extension().and_then(|s| s.to_str()) {
        Some("mp4") => "mp4",
        Some("webm") => "webm",
        _ => return Err("invalid recording format".into()),
    };
    let parent = file.parent().ok_or("missing destination")?;
    fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    // Never publish a partial copy as a completed recording, including on process exit.
    let tmp = tempfile::Builder::new()
        .suffix(&format!(".{ext}"))
        .tempfile_in(parent)
        .map_err(|e| e.to_string())?
        .into_temp_path();
    let muxed = if let Some((pcm, rate, channels)) = audio {
        match mux_video_and_pcm_audio(ffmpeg, video, pcm, rate, channels, &tmp) {
            Ok(()) => true,
            Err(e) if retry => return Err(e),
            Err(e) => {
                log_warn(&format!(
                    "[clip] audio mux failed (falling back to video-only): {e}"
                ));
                false
            }
        }
    } else {
        false
    };
    if !muxed {
        if matches!(input, ClipInput::Stream) {
            remux_video_only(ffmpeg, video, &tmp)?;
        } else {
            fs::copy(video, &tmp).map_err(|e| e.to_string())?;
        }
    }
    if !fs::symlink_metadata(&tmp).is_ok_and(|m| m.is_file() && m.len() > 0) {
        return Err("empty recording output".into());
    }
    fs::OpenOptions::new()
        .write(true)
        .open(&tmp)
        .and_then(|f| f.sync_all())
        .map_err(|e| e.to_string())?;
    tmp.persist_noclobber(file)
        .map_err(|e| e.error.to_string())?;
    Ok(muxed)
}

fn retry(db: &ShioriDb, settings: &Settings, path: &Path, ffmpeg: &Path) -> Result<bool, String> {
    let bytes = fs::read(path).map_err(|e| e.to_string())?;
    let mut pending: Pending = serde_json::from_slice(&bytes).map_err(|e| e.to_string())?;
    if let Some(parts) = &pending.recording {
        if !pending.file.try_exists().map_err(|e| e.to_string())? {
            let parent = pending.file.parent().ok_or("missing parent")?;
            let root = db.paths.active_capture_dir(settings);
            let month = parent.file_name().and_then(|s| s.to_str()).unwrap_or("");
            let name = format!("cap_{}_{}", pending.captured_at, parts.id);
            if parent.parent() != Some(root.as_path())
                || !root.is_dir()
                || chrono::NaiveDate::parse_from_str(&format!("{month}-01"), "%Y-%m-%d").is_err()
                || pending.file.file_stem().and_then(|s| s.to_str()) != Some(name.as_str())
                || (parent.exists()
                    && !fs::canonicalize(parent)
                        .ok()
                        .zip(fs::canonicalize(&root).ok())
                        .is_some_and(|(p, r)| p.starts_with(r)))
            {
                return Err("recording destination unavailable".into());
            }
            pending.publish(db, ffmpeg, true)?;
        }
    }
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
        pending.read_file_duration(ffmpeg);
        pending.insert(db, None)?;
    }
    fs::remove_file(path).map_err(|e| e.to_string())?;
    Ok(!exists)
}

pub(crate) fn recover(db: &ShioriDb, settings: &Settings) -> (usize, usize) {
    recover_with(db, settings, &crate::system::paths::resolve_ffmpeg_path())
}

fn recover_with(db: &ShioriDb, settings: &Settings, ffmpeg: &Path) -> (usize, usize) {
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
        match retry(db, settings, &path, ffmpeg) {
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
    fn fixture() -> (tempfile::TempDir, ShioriDb, Pending, PathBuf) {
        let root = tempfile::tempdir().unwrap();
        let mut paths =
            crate::system::paths::AppPaths::resolve_from(root.path(), false, None, false).unwrap();
        paths.ensure_initialized().unwrap();
        let db = ShioriDb::open(paths.clone()).unwrap();
        let parts = paths.data_dir.join("pending-recordings");
        fs::create_dir_all(&parts).unwrap();
        let id = uuid::Uuid::new_v4().to_string();
        let raw = parts.join(format!("{id}.webm"));
        let p = Pending {
            file: paths
                .captures_dir
                .join("2026-12")
                .join(format!("cap_42_{id}.webm")),
            captured_at: 42,
            title: Some("retained".into()),
            current_time: Some(1.),
            url: None,
            width: 128,
            height: 72,
            duration: Some(1.),
            fps: Some(24.),
            frames: Some("[[0,0,1]]".into()),
            recording: Some(RecordingParts {
                id,
                held: false,
                audio: None,
            }),
        };
        (root, db, p, raw)
    }

    #[test]
    fn failed_publish_leaves_no_partial_clip_and_never_replaces_an_existing_file() {
        let dir = tempfile::tempdir().unwrap();
        let raw = dir.path().join("input.webm");
        let dest = dir.path().join("saved.webm");
        let ff = dir.path().join("absent.exe");
        fs::write(&raw, []).unwrap();
        assert!(publish_clip(&ff, &raw, None, &dest, ClipInput::ReadyWebm, false).is_err());
        assert!(!dest.exists());
        assert!(publish_clip(&ff, &raw, None, &dest, ClipInput::Stream, false).is_err());
        assert!(!dest.exists());
        fs::write(&dest, b"original").unwrap();
        fs::write(&raw, b"new").unwrap();
        assert!(publish_clip(&ff, &raw, None, &dest, ClipInput::ReadyWebm, false).is_err());
        assert_eq!(fs::read(dest).unwrap(), b"original");
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 2);
    }

    #[test]
    fn failed_export_creates_no_retry_and_finished_export_retries_only_registration() {
        let (_root, db, mut p, raw) = fixture();
        let parent = p.file.parent().unwrap().to_owned();
        fs::write(&raw, b"video").unwrap();
        fs::write(&parent, b"block directory creation").unwrap();
        let ff = Path::new("unused");
        assert!(p.publish_for_registration(&db, ff).is_err());
        fs::remove_file(&parent).unwrap();
        assert_eq!(recover(&db, &Settings::default()), (0, 0));
        assert!(!p.file.exists());

        let (_, journal) = p.publish_for_registration(&db, ff).unwrap();
        let saved: Pending = serde_json::from_slice(&fs::read(journal.unwrap()).unwrap()).unwrap();
        assert!(saved.recording.is_none());
        assert_eq!(recover(&db, &Settings::default()), (1, 0));
        assert_eq!(recover(&db, &Settings::default()), (0, 0));
        assert_eq!(fs::read(&p.file).unwrap(), b"video");
        assert_eq!(db.list_image_paths().unwrap().len(), 1);
    }

    #[test]
    fn legacy_failed_destination_retries_once_and_preserves_frame_data() {
        let (_root, db, p, raw) = fixture();
        fs::write(&raw, b"original").unwrap();
        let parent = p.file.parent().unwrap();
        fs::write(parent, b"block directory creation").unwrap();
        let journal = p.journal(&db).unwrap();
        assert!(p.publish(&db, Path::new("unused"), false).is_err());
        assert_eq!(recover(&db, &Settings::default()), (0, 1));
        assert_eq!(fs::read(&raw).unwrap(), b"original");
        assert!(journal.exists());
        fs::remove_file(parent).unwrap();
        assert_eq!(recover(&db, &Settings::default()), (1, 0));
        assert_eq!(recover(&db, &Settings::default()), (0, 0));
        assert_eq!(fs::read(&p.file).unwrap(), b"original");
        assert!(!raw.exists() && !journal.exists());
        let rows = db.list_image_paths().unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(db.get_video_frames(rows[0].0).unwrap().len(), 1);
    }

    #[test]
    fn raw_files_of_a_failed_save_are_neither_registered_nor_removed() {
        let (_root, db, p, raw) = fixture();
        let files = [raw.clone(), raw.with_extension("pcm")];
        for file in &files {
            fs::write(file, b"cut off").unwrap();
        }
        assert_eq!(recover(&db, &Settings::default()), (0, 0));
        // Another take being recovered must not sweep them away either.
        let (id, mut next) = (uuid::Uuid::new_v4().to_string(), p);
        let next_raw = raw.with_file_name(format!("{id}.webm"));
        fs::write(&next_raw, b"finished").unwrap();
        next.file.set_file_name(format!("cap_42_{id}.webm"));
        next.recording.as_mut().unwrap().id = id;
        next.journal(&db).unwrap();
        assert_eq!(recover(&db, &Settings::default()), (1, 0));
        assert_eq!(db.list_image_paths().unwrap().len(), 1);
        assert!(!next_raw.exists());
        for file in &files {
            assert_eq!(fs::read(file).unwrap(), b"cut off");
        }
    }

    #[test]
    fn interrupted_after_publish_does_not_need_raw_inputs_or_overwrite_output() {
        let (_root, db, p, raw) = fixture();
        fs::write(&raw, b"original").unwrap();
        p.journal(&db).unwrap();
        p.publish(&db, Path::new("unused"), false).unwrap();
        assert!(!raw.exists());
        assert_eq!(recover(&db, &Settings::default()), (1, 0));
        assert_eq!(fs::read(&p.file).unwrap(), b"original");
    }

    #[test]
    fn missing_drive_is_not_recreated_or_redirected() {
        let (root, db, mut p, raw) = fixture();
        let drive = root.path().join("missing");
        let mut settings = Settings::default();
        settings.capture_root = Some(drive.to_string_lossy().into());
        p.file = drive.join("2026-12").join(p.file.file_name().unwrap());
        fs::write(&raw, b"original").unwrap();
        p.journal(&db).unwrap();
        assert_eq!(recover(&db, &settings), (0, 1));
        assert!(!drive.exists());
        fs::create_dir(&drive).unwrap();
        assert_eq!(recover(&db, &Settings::default()), (0, 1));
        assert!(!p.file.exists() && raw.exists());
        assert_eq!(recover(&db, &settings), (1, 0));
    }

    #[test]
    fn real_mp4_retry_uses_the_held_tail_and_never_registers_a_failed_remux() {
        use crate::video::ffmpeg::{ffmpeg_command, get_video_packet_pts};
        let ff = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../app/resources/ffmpeg.exe");
        if !ff.is_file() {
            return;
        }
        let (_root, db, mut p, raw) = fixture();
        p.file.set_extension("mp4");
        p.recording.as_mut().unwrap().held = true;
        let raw = raw.with_extension("mkv");
        let held = raw.with_extension("hold.mkv");
        fs::write(&raw, b"unextended").unwrap();
        fs::write(&held, b"invalid").unwrap();
        p.journal(&db).unwrap();
        let settings = Settings::default();
        assert_eq!(recover_with(&db, &settings, &ff), (0, 1));
        assert!(!p.file.exists() && raw.exists() && held.exists());
        assert!(db.list_image_paths().unwrap().is_empty());
        assert!(ffmpeg_command(&ff)
            .args([
                "-loglevel",
                "error",
                "-y",
                "-f",
                "lavfi",
                "-i",
                "testsrc2=size=128x72:rate=24:duration=1",
                "-c:v",
                "libopenh264"
            ])
            .arg(&held)
            .status()
            .unwrap()
            .success());
        assert_eq!(recover_with(&db, &settings, &ff), (1, 0));
        assert_eq!(get_video_packet_pts(&ff, &p.file).unwrap().len(), 24);
        assert!(!raw.exists() && !held.exists());
    }

    #[test]
    fn real_mux_retry_keeps_audio_and_video_until_success() {
        use crate::video::ffmpeg::{ffmpeg_command, get_video_packet_pts};
        let ff = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../app/resources/ffmpeg.exe");
        if !ff.is_file() {
            return;
        }
        let (_root, db, mut p, raw) = fixture();
        let pcm = raw.with_extension("pcm");
        fs::write(&pcm, vec![0u8; 48000 * 4]).unwrap();
        assert!(ffmpeg_command(&ff)
            .args([
                "-loglevel",
                "error",
                "-f",
                "lavfi",
                "-i",
                "testsrc2=size=128x72:rate=24:duration=1",
                "-c:v",
                "libvpx"
            ])
            .arg(&raw)
            .status()
            .unwrap()
            .success());
        p.duration = Some(0.42); // Journal predates final muxing.
        p.recording.as_mut().unwrap().audio = Some((48000, 2));
        p.journal(&db).unwrap();
        let settings = Settings::default();
        assert_eq!(
            recover_with(&db, &settings, Path::new("missing-ffmpeg.exe")),
            (0, 1)
        );
        assert!(pcm.exists() && raw.exists() && !p.file.exists());
        assert_eq!(recover_with(&db, &settings, &ff), (1, 0));
        assert!(!pcm.exists() && !raw.exists());
        let id = db.list_image_paths().unwrap()[0].0;
        let saved = db.get_image(id).unwrap().unwrap().duration.unwrap().0;
        assert!((saved - 1.0).abs() < 0.05, "{saved}");
        assert_eq!(get_video_packet_pts(&ff, &p.file).unwrap().len(), 24);
        assert!(ffmpeg_command(&ff)
            .args(["-loglevel", "error", "-i"])
            .arg(&p.file)
            .args(["-map", "0:a:0", "-f", "null", "-"])
            .status()
            .unwrap()
            .success());
    }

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
            recording: None,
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
