use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use base64::Engine as _;
use tauri::{AppHandle, Emitter};

use crate::capture::pipeline::CaptureDoneEvent;
use crate::capture::tagger::{spawn_auto_tag, TaggerService};
use crate::capture::thumb::{extract_video_thumb, thumb_path_for};
use crate::db::ShioriDb;
use crate::system::busy::{BusyTaskKind, BusyTasks};
use crate::system::paths::capture_file_name;
use crate::system::settings::SettingsStore;
use crate::system::window::emit_or_queue_notice;
use crate::types::{
    FiniteF64, ImageTagSource, JsInt, Lang, MediaType, TrimProgress, TrimVideoResult,
};
use crate::video::ffmpeg::{
    detect_recording_encoder, get_timeline_strip, get_video_duration, get_video_frame_pts,
    trim_webm,
};
use crate::video::frames::{confirmed_start, count_frame_table, slice_frame_table, StoredFrame};
use crate::video::recorder::verify_clip_frames;

/// Matches `app/src/shared/constants.ts` (`MIN_TRIM_SECONDS = 0.1`).
const MIN_TRIM_SECONDS: f64 = 0.1;

fn trim_start(original: Option<f64>, in_sec: f64, sliced: &[StoredFrame]) -> Option<f64> {
    if in_sec == 0.0 {
        return original;
    }
    confirmed_start(sliced).or_else(|| original.map(|start| start + in_sec))
}

// Muxing audio can shift every video PTS by the same amount. When the entire
// selected sequence survived, use its indices: nearest absolute PTS can assign
// two different pictures to the same frame. Keep time matching for rate changes.
fn trimmed_table(
    table: &[StoredFrame],
    original: &[f64],
    output: &[f64],
    start: f64,
    end: f64,
) -> (Vec<StoredFrame>, Option<Vec<usize>>) {
    let first = original.partition_point(|&t| t < start);
    let limit = original.partition_point(|&t| t < end);
    if !output.is_empty() && limit.checked_sub(first) == Some(output.len()) {
        let selected = &original[first..limit];
        // FFmpeg encodes these timestamps at millisecond resolution.
        let same_timing = selected.iter().zip(output).all(|(a, b)| {
            ((a - selected[0]) - (b - output[0])).abs() <= 0.001 + 1e-9
        });
        if same_timing {
            let mut kept = Vec::new();
            let mut rows = Vec::new();
            for (index, row) in table.iter().enumerate() {
                if (first..limit).contains(&row.frame_index) {
                    kept.push(index);
                    let mut copy = row.clone();
                    copy.frame_index -= first;
                    rows.push(copy);
                }
            }
            return (rows, Some(kept));
        }
    }
    (slice_frame_table(table, original, output, start), None)
}

fn copy_without_audio(remove_audio: bool, whole_clip: Option<bool>, start: f64, end: f64, duration: Option<f64>) -> bool {
    // Only older callers need timestamp-based inference.
    remove_audio && whole_clip.unwrap_or_else(|| {
        start == 0.0 && duration.is_some_and(|d| end >= d - 0.01)
    })
}

#[derive(Clone, Default)]
pub struct TrimCoordinator {
    trimming_ids: Arc<Mutex<HashSet<i64>>>,
}

fn trim_failed(code: &str) -> TrimVideoResult {
    TrimVideoResult {
        ok: false,
        new_id: None,
        error: Some(code.to_string()),
    }
}

/// Generates a base64-encoded horizontal JPEG thumbnail strip for `VideoTrimmer`
/// (matching `app/src/main/ipc/ipc-video.ts` `videoGetTimelineStrip`).
pub fn build_timeline_strip_base64(
    db: &ShioriDb,
    settings: &SettingsStore,
    ffmpeg_path: &PathBuf,
    image_id: i64,
    count: i32,
) -> Option<String> {
    if image_id <= 0 || count <= 0 || count > 30 {
        return None;
    }
    let image = db.get_image(image_id).ok().flatten()?;
    if image.media_type != Some(MediaType::Video) {
        return None;
    }
    let bases = db.paths.allowed_media_bases(&settings.get());
    let real_path = db.resolve_media_path(image_id, "media", &bases)?;
    let duration = image
        .duration
        .map(|d| d.0)
        .filter(|&d| d > 0.0 && d.is_finite())
        .or_else(|| get_video_duration(ffmpeg_path, &real_path))?;
    if !(duration > 0.0 && duration.is_finite()) {
        return None;
    }
    let jpeg = get_timeline_strip(ffmpeg_path, &real_path, duration, count as u32).ok()?;
    Some(base64::engine::general_purpose::STANDARD.encode(jpeg))
}

impl TrimCoordinator {
    /// Trims a video clip `[in_sec, out_sec]`, optionally stripping audio, preserves manual tags,
    /// slices and re-verifies the `video_frames` table, and emits `shiori://trim-progress` +
    /// `shiori://capture`. Direct port of `app/src/main/ipc/ipc-video.ts` (`videoTrim`).
    #[allow(clippy::too_many_arguments)]
    pub async fn trim_video(
        &self,
        app: AppHandle,
        db: ShioriDb,
        settings_store: SettingsStore,
        ffmpeg_path: PathBuf,
        busy: BusyTasks,
        tagger: TaggerService,
        image_id: i64,
        in_sec: f64,
        out_sec: f64,
        remove_audio: bool,
        whole_clip: Option<bool>,
    ) -> TrimVideoResult {
        if image_id <= 0 {
            return trim_failed("invalid_id");
        }
        if !in_sec.is_finite() || in_sec < 0.0 {
            return trim_failed("invalid_in");
        }
        if !out_sec.is_finite() || out_sec <= in_sec || out_sec - in_sec < MIN_TRIM_SECONDS {
            return trim_failed("invalid_out");
        }

        {
            let Ok(mut set) = self.trimming_ids.lock() else {
                return trim_failed("already_trimming");
            };
            if !set.insert(image_id) {
                return trim_failed("already_trimming");
            }
        }

        struct TrimIdGuard {
            set: Arc<Mutex<HashSet<i64>>>,
            id: i64,
        }
        impl Drop for TrimIdGuard {
            fn drop(&mut self) {
                if let Ok(mut s) = self.set.lock() {
                    s.remove(&self.id);
                }
            }
        }
        let _id_guard = TrimIdGuard {
            set: self.trimming_ids.clone(),
            id: image_id,
        };
        let Some(_busy_guard) = busy.begin(BusyTaskKind::Trim) else {
            return trim_failed("canceled");
        };

        let settings = settings_store.get();
        let lang = settings.language;

        let Some(image) = db.get_image(image_id).ok().flatten() else {
            return trim_failed("not_found");
        };
        if image.media_type != Some(MediaType::Video) {
            return trim_failed("not_found");
        }

        let bases = db.paths.allowed_media_bases(&settings);
        let Some(real_path) = db.resolve_media_path(image_id, "media", &bases) else {
            return trim_failed("path_error");
        };

        let ff_probe = ffmpeg_path.clone();
        let rp_probe = real_path.clone();
        let duration = match image.duration.map(|d| d.0) {
            Some(d) if d.is_finite() && d > 0.0 => Some(d),
            _ => tauri::async_runtime::spawn_blocking(move || {
                get_video_duration(&ff_probe, &rp_probe)
            })
            .await
            .ok()
            .flatten(),
        };
        let copy_video = copy_without_audio(remove_audio, whole_clip, in_sec, out_sec, duration);
        let (in_sec, out_sec) = if copy_video {
            (0.0, duration.unwrap_or(out_sec))
        } else {
            (in_sec, out_sec)
        };
        if let Some(d) = duration {
            if out_sec > d + 0.1 {
                return trim_failed("invalid_out");
            }
        }

        let ts = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_millis() as i64)
            .unwrap_or(0);
        let sub_dir = match db.paths.ensure_capture_sub_dir(&settings, ts) {
            Ok(d) => d,
            Err(err) => return trim_failed(&err.chars().take(200).collect::<String>()),
        };
        let src_is_mp4 = real_path
            .extension()
            .and_then(|s| s.to_str())
            .map(|s| s.eq_ignore_ascii_case("mp4"))
            .unwrap_or(false);
        let out_ext = if copy_video {
            if src_is_mp4 { ".mp4" } else { ".webm" }
        } else if detect_recording_encoder(&ffmpeg_path).is_mp4() {
            ".mp4"
        } else {
            ".webm"
        };
        let webm_out = sub_dir.join(capture_file_name(ts, out_ext));
        let thumb_out = thumb_path_for(&db.paths, &webm_out, ".png");

        let app_prog = app.clone();
        let ff_trim = ffmpeg_path.clone();
        let rp_trim = real_path.clone();
        let out_trim = webm_out.clone();
        let encode_res = tauri::async_runtime::spawn_blocking(move || {
            let mut last_percent: i32 = -1;
            trim_webm(
                &ff_trim,
                &rp_trim,
                &out_trim,
                in_sec,
                out_sec,
                remove_audio,
                copy_video,
                move |ratio| {
                    let pct = (ratio * 100.0).floor() as i32;
                    if pct == last_percent {
                        return;
                    }
                    last_percent = pct;
                    let _ = app_prog.emit(
                        "shiori://trim-progress",
                        TrimProgress {
                            ratio: FiniteF64::from(ratio),
                            phase: "encode".to_string(),
                        },
                    );
                },
            )
        })
        .await;

        match encode_res {
            Ok(Ok(())) => {}
            Ok(Err(err)) => {
                let _ = std::fs::remove_file(&webm_out);
                let _ = std::fs::remove_file(&thumb_out);
                return trim_failed(&err.chars().take(200).collect::<String>());
            }
            Err(err) => {
                let _ = std::fs::remove_file(&webm_out);
                let _ = std::fs::remove_file(&thumb_out);
                return trim_failed(&format!("trim task failed: {err}").chars().take(200).collect::<String>());
            }
        }

        let _ = app.emit(
            "shiori://trim-progress",
            TrimProgress {
                ratio: FiniteF64::from(1.0),
                phase: "finish".to_string(),
            },
        );

        let ff_thumb = ffmpeg_path.clone();
        let out_for_thumb = webm_out.clone();
        let thumb_dest = thumb_out.clone();
        let thumb_ok = tauri::async_runtime::spawn_blocking(move || {
            extract_video_thumb(&ff_thumb, &out_for_thumb, &thumb_dest).is_ok()
        })
        .await
        .unwrap_or(false);
        let thumb_saved = if thumb_ok {
            Some(thumb_out.to_string_lossy().to_string())
        } else {
            None
        };

        let manual_tags: Vec<_> = db
            .get_image_tags(image_id)
            .unwrap_or_default()
            .into_iter()
            .filter(|t| t.source == ImageTagSource::Manual)
            .collect();

        // Choose the source time before announcing the clip. The recording clock
        // keeps advancing through pauses and does not follow browser seeks.
        let table = db.get_video_frames(image_id).unwrap_or_default();
        let (sliced, kept) = if table.is_empty() {
            (Vec::new(), None)
        } else if copy_video {
            (table.clone(), Some((0..table.len()).collect()))
        } else {
            let ff_pts = ffmpeg_path.clone();
            let rp_pts = real_path.clone();
            let out_pts = webm_out.clone();
            let (orig_pts, trimmed_pts) = tauri::async_runtime::spawn_blocking(move || {
                let orig_pts = get_video_frame_pts(&ff_pts, &rp_pts);
                let trimmed_pts = get_video_frame_pts(&ff_pts, &out_pts);
                (orig_pts, trimmed_pts)
            })
            .await
            .unwrap_or_default();
            trimmed_table(&table, &orig_pts, &trimmed_pts, in_sec, out_sec)
        };

        let new_id = match db.insert_media_full(
            &webm_out.to_string_lossy(),
            ts,
            None,
            image.title.as_deref(),
            trim_start(image.current_time.map(|ct| ct.0), in_sec, &sliced),
            image.url.as_deref(),
            image.width,
            image.height,
            None,
            "video",
            Some(out_sec - in_sec),
            image.fps.map(|f| f.0),
            thumb_saved.as_deref(),
            image.source,
        ) {
            Ok(id) => id,
            Err(err) => {
                let _ = std::fs::remove_file(&webm_out);
                if thumb_ok {
                    let _ = std::fs::remove_file(&thumb_out);
                }
                return trim_failed(&err.chars().take(200).collect::<String>());
            }
        };

        if !manual_tags.is_empty() && db.add_tags_for_image(new_id, &manual_tags).is_err() {
            let msg = match lang {
                Lang::Ja => "タグを保存できませんでした。撮ったものは保存されています。",
                Lang::En => "Could not save the tags. The capture itself was saved.",
            };
            emit_or_queue_notice(&app, "warning", msg, false);
        }

        // Publish only after the new sheet is readable. Never replace a user's edits.
        let saved = !sliced.is_empty() && db.save_video_frames_and_counts(
            new_id, &sliced, count_frame_table(&sliced), None,
        ).is_ok();
        if db.copy_trimmed_timesheet(image_id, new_id, &table, kept.as_deref()).is_err() {
            let msg = match lang {
                Lang::Ja => "タイムシートを引き継げませんでした。元の動画の記入は残っています。",
                Lang::En => "Could not copy the timesheet. Your entries remain on the original clip.",
            };
            emit_or_queue_notice(&app, "warning", msg, false);
        }
        let _ = app.emit(
            "shiori://capture",
            CaptureDoneEvent {
                id: Some(new_id),
                image_path: webm_out.to_string_lossy().to_string(),
            },
        );
        if thumb_ok {
            spawn_auto_tag(app.clone(), db.clone(), tagger, new_id, thumb_out.clone(), false);
        }

        if saved {
            let app_v = app.clone();
            let db_v = db.clone();
            let ff_v = ffmpeg_path.clone();
            let path_v = webm_out.clone();
            tauri::async_runtime::spawn_blocking(move || {
                verify_clip_frames(
                    &app_v, &db_v, &ff_v, new_id, &path_v, &sliced, None, None, &[],
                );
            });
        }

        TrimVideoResult {
            ok: true,
            new_id: Some(JsInt(new_id)),
            error: None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::video::ffmpeg::{ffmpeg_command, get_video_meta};

    #[test]
    fn mux_offset_preserves_picture_order_and_missed_rows() {
        let table = crate::video::frames::decode_frames(
            "[[5,0,1],[5.04,1,1],[5.08,2,1],[5.12,2,0],[5.16,3,1],[5.20,4,1]]",
        ).unwrap();
        let pts = [0.165, 0.205, 0.245, 0.285, 0.336];
        for base in [0.0, 0.007, 0.021, 0.050] {
            let output = [base, base + 0.040, base + 0.080];
            let (rows, kept) = trimmed_table(&table, &pts, &output, 0.205, 0.336);
            assert_eq!(kept, Some(vec![1, 2, 3, 4]));
            let indices: Vec<_> = rows.iter().map(|r| (r.frame_index, r.captured)).collect();
            assert_eq!(indices, [(0, true), (1, true), (1, false), (2, true)]);
            assert_eq!(trim_start(Some(5.0), 0.205, &rows), Some(5.04));
        }
        for output in [&[0.0, 0.080][..], &[0.0, 0.010, 0.080]] {
            assert_eq!(
                trimmed_table(&table, &pts, output, 0.205, 0.336),
                (slice_frame_table(&table, &pts, output, 0.205), None),
            );
        }
    }

    #[test]
    fn trim_start_uses_source_time_after_seek_and_preserves_an_unchanged_start() {
        use crate::video::frames::FrameVerify;
        let row = StoredFrame {
            media_time: 3.879, frame_index: 2, captured: true, verified: FrameVerify::Unknown,
            misaligned: false, after_seek: true, paused: false, unconfirmed: false, presented_frames: Some(128),
            anime_gap_missing: None,
        };
        let mut sliced = slice_frame_table(&[row], &[0.0, 1.68, 1.736], &[0.0, 0.042], 1.736);
        let original = Some(21.897);
        assert_eq!(trim_start(original, 1.736, &sliced), Some(3.879));
        assert_eq!(trim_start(original, 0.0, &sliced), original);
        assert_eq!(trim_start(None, 1.736, &sliced), Some(3.879));
        sliced[0].unconfirmed = true;
        assert_eq!(trim_start(original, 1.736, &sliced), Some(21.897 + 1.736));
        assert_eq!(trim_start(None, 1.736, &[]), None);
        assert_eq!(trim_start(original, 1.736, &[]), Some(21.897 + 1.736));
    }

    #[test]
    fn explicit_range_wins_over_timestamp_rounding() {
        assert!(!copy_without_audio(true, Some(false), 0.0, 1.995, Some(2.0)));
        assert!(!copy_without_audio(false, Some(true), 0.0, 2.0, Some(2.0)));
        assert!(copy_without_audio(true, None, 0.0, 2.0, Some(2.0)));
    }

    #[test]
    fn mute_whole_vp8_opus_preserves_all_video_packets() {
        let ff = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../app/resources/ffmpeg.exe");
        if !ff.is_file() { return; }
        let tmp = tempfile::tempdir().unwrap();
        let src = tmp.path().join("clip.webm");
        let dst = tmp.path().join("muted.webm");
        assert!(ffmpeg_command(&ff).args([
            "-v", "error", "-f", "lavfi", "-i", "testsrc2=size=160x90:rate=24:duration=2",
            "-f", "lavfi", "-i", "sine=frequency=440:duration=2", "-c:v", "libvpx", "-c:a", "libopus",
        ]).arg(&src).status().unwrap().success());
        let pts = get_video_frame_pts(&ff, &src);
        assert!(pts[0] > 0.0);
        let end = pts.last().unwrap() + 1.0 / 24.0;
        let copy = copy_without_audio(true, Some(true), pts[0], end, get_video_duration(&ff, &src));
        trim_webm(&ff, &src, &dst, pts[0], end, true, copy, |_| {}).unwrap();
        assert_eq!(get_video_meta(&ff, &dst).unwrap().codec.as_deref(), Some("vp8"));
        let packets = |path: &std::path::Path| {
            let result = ffmpeg_command(&ff).args(["-v", "error", "-i"]).arg(path)
                .args(["-map", "0", "-c", "copy", "-f", "framecrc", "-"]).output().unwrap();
            assert!(result.status.success());
            String::from_utf8(result.stdout).unwrap().lines()
                .filter(|l| !l.starts_with('#'))
                .map(|l| (l.starts_with("0,"), l.split(',').nth(5).unwrap().to_owned()))
                .collect::<Vec<_>>()
        };
        let mut input = packets(&src);
        assert!(input.iter().any(|(video, _)| !video));
        input.retain(|(video, _)| *video);
        assert_eq!(input.len(), 48);
        assert_eq!(packets(&dst), input);
    }
}
