use super::ffmpeg::{ffmpeg_command, get_video_frame_pts, wait_child_with_timeout};
use super::frames::StoredFrame;
use crate::capture::{import_ocr, pipeline::CaptureDoneEvent, recovery, tagger, thumb};
use crate::db::ShioriDb;
use crate::system::paths::capture_file_name;
use crate::types::{MediaType, Settings};
use std::{path::Path, process::Stdio, time::Duration};
use tauri::{AppHandle, Emitter};

fn file_index(pts: &[f64], seconds: f64) -> Option<usize> {
    if !seconds.is_finite()
        || seconds < 0.0
        || pts.is_empty()
        || pts.iter().any(|v| !v.is_finite())
        || pts.windows(2).any(|w| w[0] > w[1])
    {
        return None;
    }
    // A clip can start with audio before the first video picture.
    Some(pts.partition_point(|&t| t <= seconds).saturating_sub(1))
}

fn source_time(table: &[StoredFrame], index: usize, row: Option<i32>) -> Option<f64> {
    let matches = |r: &StoredFrame| {
        r.captured
            && !r.unconfirmed
            && !r.misaligned
            && r.frame_index == index
            && r.media_time.is_finite()
            && r.media_time >= 0.0
    };
    if let Some(n) = row {
        let r = table.get(usize::try_from(n).ok()?)?;
        return matches(r).then_some(r.media_time);
    }
    let mut rows = table.iter().filter(|r| matches(r));
    let first = rows.next()?;
    rows.next().is_none().then_some(first.media_time)
}

// Decode in presentation order. Seeking to a rounded timestamp can select
// an adjacent picture, especially with variable recording intervals.
fn extract(ffmpeg: &Path, video: &Path, index: usize, dst: &Path) -> Result<(i32, i32), String> {
    let tmp = tempfile::NamedTempFile::new_in(dst.parent().ok_or("invalid path")?)
        .map_err(|e| e.to_string())?;
    let mut child = ffmpeg_command(ffmpeg)
        .args([
            "-v",
            "error",
            "-format_whitelist",
            "matroska,mov",
            "-protocol_whitelist",
            "file",
            "-i",
        ])
        .arg(video)
        .args([
            "-map",
            "0:v:0",
            "-an",
            "-vf",
            &format!(r"select=eq(n\,{index})"),
            "-frames:v",
            "1",
            "-c:v",
            "png",
            "-f",
            "image2pipe",
            "pipe:1",
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::from(tmp.reopen().map_err(|e| e.to_string())?))
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| e.to_string())?;
    if !wait_child_with_timeout(&mut child, Duration::from_secs(60))?.success() {
        return Err("still extraction failed".into());
    }
    let (w, h) = image::ImageReader::open(tmp.path())
        .map_err(|e| e.to_string())?
        .with_guessed_format()
        .map_err(|e| e.to_string())?
        .into_dimensions()
        .map_err(|e| e.to_string())?;
    tmp.as_file().sync_all().map_err(|e| e.to_string())?;
    tmp.persist_noclobber(dst)
        .map_err(|e| e.error.to_string())?;
    Ok((w as i32, h as i32))
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn save(
    app: &AppHandle,
    db: &ShioriDb,
    settings: &Settings,
    tagger: &tagger::TaggerService,
    ffmpeg: &Path,
    id: i64,
    seconds: f64,
    row: Option<i32>,
) -> Result<bool, String> {
    let video = db
        .get_image(id)?
        .filter(|v| v.media_type == Some(MediaType::Video))
        .ok_or("video not found")?;
    let path = db
        .resolve_media_path(id, "media", &db.paths.allowed_media_bases(settings))
        .ok_or("invalid video path")?;
    let pts = get_video_frame_pts(ffmpeg, &path);
    let index = file_index(&pts, seconds).ok_or("invalid position")?;
    let time = db
        .get_video_frames(id)
        .and_then(|table| source_time(&table, index, row));
    let now = chrono::Utc::now().timestamp_millis();
    let dest = db
        .paths
        .ensure_capture_sub_dir(settings, now)?
        .join(capture_file_name(now, ".png"));
    let (w, h) = extract(ffmpeg, &path, index, &dest)?;
    let thumb = thumb::thumb_path_for(&db.paths, &dest, ".jpg");
    let preview = thumb::create_image_thumb(&dest, &thumb)
        .ok()
        .map(|_| thumb.to_string_lossy());
    let saved = recovery::register(
        app,
        settings.language,
        db,
        &dest,
        now,
        video.title.as_deref(),
        time,
        video.url.as_deref(),
        w,
        h,
        None,
        None,
        preview.as_deref(),
        None,
    )?;
    let _ = app.emit(
        "shiori://capture",
        CaptureDoneEvent {
            id: Some(saved),
            image_path: dest.to_string_lossy().into_owned(),
        },
    );
    import_ocr::enqueue(app, saved);
    let target = if preview.is_some() { thumb } else { dest };
    tagger::spawn_auto_tag(
        app.clone(),
        db.clone(),
        tagger.clone(),
        saved,
        target,
        false,
    );
    Ok(time.is_some())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::video::frames::decode_frames;

    #[test]
    fn variable_intervals_and_invalid_positions() {
        let pts = [0.007, 0.04, 0.3];
        assert_eq!(file_index(&pts, 0.), Some(0));
        assert_eq!(file_index(&pts, 0.04), Some(1));
        assert_eq!(file_index(&pts, 0.299), Some(1));
        assert_eq!(file_index(&pts, 0.31), Some(2));
        assert_eq!(file_index(&pts, f64::NAN), None);
        assert_eq!(file_index(&[0.2, 0.1], 0.1), None);
        assert_eq!(file_index(&[], 0.), None);
    }

    #[test]
    fn source_position_follows_seek_and_never_guesses_missing_rows() {
        let mut rows = decode_frames("[[42,0,1],[3,2,1],[3.04,2,0],[3.08,3,1,0,1]]").unwrap();
        assert_eq!(source_time(&rows, 2, Some(1)), Some(3.));
        assert_eq!(source_time(&rows, 2, Some(2)), None);
        assert_eq!(source_time(&rows, 1, Some(1)), None);
        assert_eq!(source_time(&rows, 3, Some(3)), None);
        assert_eq!(source_time(&rows, 0, Some(8)), None);
        rows[2].captured = true;
        assert_eq!(source_time(&rows, 2, None), None);
        rows[1].unconfirmed = true;
        assert_eq!(source_time(&rows, 2, Some(1)), None);
    }

    #[test]
    fn bundled_ffmpeg_extracts_selected_picture_without_overwriting() {
        let ff = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../app/resources/ffmpeg.exe");
        if !ff.is_file() {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let video = dir.path().join("clip.webm");
        let dst = dir.path().join("still.png");
        for (i, color) in [[255u8, 0, 0], [0, 255, 0], [0, 0, 255]]
            .into_iter()
            .enumerate()
        {
            image::RgbImage::from_pixel(96, 64, image::Rgb(color))
                .save(dir.path().join(format!("{i}.png")))
                .unwrap();
        }
        assert!(ffmpeg_command(&ff)
            .args(["-v", "error", "-framerate", "10", "-i"])
            .arg(dir.path().join("%d.png"))
            .args(["-c:v", "libvpx", "-threads", "1"])
            .arg(&video)
            .status()
            .unwrap()
            .success());
        let pts = get_video_frame_pts(&ff, &video);
        assert_eq!(pts.len(), 3);
        let index = file_index(&pts, 0.15).unwrap();
        assert_eq!(extract(&ff, &video, index, &dst).unwrap(), (96, 64));
        assert!(extract(&ff, &video, 0, &dst).is_err());
        let pixel = image::open(&dst).unwrap().to_rgb8().get_pixel(10, 10).0;
        assert!(pixel[1] > 220 && pixel[0] < 30 && pixel[2] < 30);
        let missing = dir.path().join("missing.png");
        assert!(extract(&ff, &video, 4, &missing).is_err());
        assert!(!missing.exists());
    }
}
