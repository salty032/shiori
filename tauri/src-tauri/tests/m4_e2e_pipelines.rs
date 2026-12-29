//! Real-file End-to-End integration tests for Shiori v2's M4 backend pipelines:
//! - Real image & video thumbnail generation + H.264 MP4 export + timeline strip (using bundled ffmpeg.exe)
//! - Real VP9+Opus video trim (with & without audio) + frame-table slicing + DB clip frames readback
//! - Real Share Export -> Share Import roundtrip in BOTH `restore` and `receive` modes
//!   (real PNG + real WebM + video_frames + timesheet + manual-only tag preservation)
//! - Real Capture-Root move + SQLite transactional filepath rewrite + conflict rollback

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use image::{ImageBuffer, Rgb};
use shiori_lib::capture::share::{build_share_entry, parse_share_entry, ShareEntryParse};
use shiori_lib::capture::thumb::{create_image_thumb, extract_video_thumb};
use shiori_lib::db::timesheet::sanitize_timesheet_json_max_frame;
use shiori_lib::db::ShioriDb;
use shiori_lib::system::move_captures::{move_capture_files, plan_capture_move, MoveOutcome};
use shiori_lib::system::paths::{resolve_ffmpeg_path, AppPaths};
use shiori_lib::types::{ImageSource, ImageTagSource, LibraryImportMode};
use shiori_lib::video::ffmpeg::{
    ffmpeg_command, get_timeline_strip, get_video_frame_pts, get_video_meta, transcode_to_h264,
    trim_webm,
};
use shiori_lib::video::frames::{
    count_frame_table, decode_frames, encode_frames, slice_frame_table, FrameVerify, StoredFrame,
};

fn bundled_ffmpeg() -> PathBuf {
    let resolved = resolve_ffmpeg_path();
    if resolved.is_file() {
        return resolved;
    }
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let fallback = manifest_dir
        .join("..")
        .join("..")
        .join("app")
        .join("resources")
        .join("ffmpeg.exe");
    assert!(
        fallback.is_file(),
        "Bundled ffmpeg.exe not found at {} or {}",
        resolved.display(),
        fallback.display()
    );
    fallback
}

fn open_isolated_db(root: &Path, name: &str) -> ShioriDb {
    let data_dir = root.join(name);
    let mut paths = AppPaths::resolve_from(root, false, Some(data_dir), true).unwrap();
    paths.ensure_initialized().unwrap();
    ShioriDb::open(paths).unwrap()
}

fn write_test_png(path: &Path, w: u32, h: u32) {
    if let Some(p) = path.parent() {
        std::fs::create_dir_all(p).unwrap();
    }
    let img = ImageBuffer::from_fn(w, h, |x, y| {
        Rgb([(x % 256) as u8, (y % 256) as u8, ((x + y) % 256) as u8])
    });
    img.save(path).unwrap();
}

fn generate_test_webm(ffmpeg: &Path, out: &Path, duration_sec: &str) {
    if let Some(p) = out.parent() {
        std::fs::create_dir_all(p).unwrap();
    }
    let status = ffmpeg_command(ffmpeg)
        .args([
            "-hide_banner",
            "-loglevel",
            "error",
            "-y",
            "-f",
            "lavfi",
            "-i",
            &format!("testsrc2=size=320x180:rate=24:duration={duration_sec}"),
            "-f",
            "lavfi",
            "-i",
            &format!("sine=frequency=440:duration={duration_sec}"),
            "-c:v",
            "libvpx-vp9",
            "-deadline",
            "realtime",
            "-cpu-used",
            "8",
            "-g",
            "10",
            "-pix_fmt",
            "yuv420p",
            "-c:a",
            "libopus",
            "-b:a",
            "96k",
            &out.to_string_lossy(),
        ])
        .status()
        .expect("spawn ffmpeg to generate test webm");
    assert!(status.success(), "ffmpeg failed generating test webm");
    assert!(out.is_file());
}

#[test]
fn real_image_and_video_thumb_plus_h264_export_and_timeline_strip() {
    let tmp = tempfile::tempdir().unwrap();
    let ffmpeg = bundled_ffmpeg();

    // 1. Real PNG -> JPEG thumbnail
    let png_path = tmp.path().join("cap.png");
    let img_thumb = tmp.path().join("thumbs").join("cap.jpg");
    write_test_png(&png_path, 640, 360);
    create_image_thumb(&png_path, &img_thumb).expect("create image thumb");
    assert!(img_thumb.is_file());
    let (tw, th) = image::image_dimensions(&img_thumb).unwrap();
    assert_eq!((tw, th), (480, 270));

    // 2. Real WebM -> PNG video thumbnail (with 60s timeout)
    let webm_path = tmp.path().join("clip.webm");
    generate_test_webm(&ffmpeg, &webm_path, "1.5");
    let vid_thumb = tmp.path().join("thumbs").join("clip.png");
    extract_video_thumb(&ffmpeg, &webm_path, &vid_thumb).expect("extract video thumb");
    assert!(vid_thumb.is_file());
    let (vw, vh) = image::image_dimensions(&vid_thumb).unwrap();
    assert_eq!(vw, 480);
    assert!(vh > 0);

    // 3. Real timeline strip JPEG
    let strip = get_timeline_strip(&ffmpeg, &webm_path, 1.5, 6).expect("timeline strip");
    assert!(strip.starts_with(&[0xFF, 0xD8]), "strip must be valid JPEG");

    // 4. Real H.264/MP4 transcode
    let mp4_path = tmp.path().join("export").join("clip.mp4");
    transcode_to_h264(
        &ffmpeg,
        &webm_path,
        &mp4_path,
        Some(320),
        Some(180),
        Some(24.0),
        None,
    )
    .expect("transcode_to_h264");
    assert!(mp4_path.is_file());
    let meta = get_video_meta(&ffmpeg, &mp4_path).expect("get_video_meta on mp4");
    assert_eq!(meta.codec.as_deref(), Some("h264"));
    assert!(meta.duration.unwrap_or(0.0) > 1.2);
}

#[test]
fn real_video_trim_and_frame_slice_end_to_end() {
    let tmp = tempfile::tempdir().unwrap();
    let ffmpeg = bundled_ffmpeg();
    let db = open_isolated_db(tmp.path(), "trim-db");

    let src_webm = db.paths.captures_dir.join("2026-12").join("src.webm");
    generate_test_webm(&ffmpeg, &src_webm, "2.0");
    let orig_pts = get_video_frame_pts(&ffmpeg, &src_webm);
    assert!(orig_pts.len() >= 40, "expected >=40 frames, got {}", orig_pts.len());

    // Build stored frame table matching original PTS
    let table: Vec<StoredFrame> = orig_pts
        .iter()
        .enumerate()
        .map(|(i, &pts)| StoredFrame {
            media_time: 10.0 + pts,
            frame_index: i,
            captured: true,
            verified: FrameVerify::Unknown,
            misaligned: false,
            after_seek: false,
            paused: false,
            unconfirmed: false,
            presented_frames: Some(100 + i as i64),
            anime_gap_missing: None,
        })
        .collect();

    // Trim [0.5s, 1.5s] removing audio
    let trimmed_webm = db.paths.captures_dir.join("2026-12").join("trimmed.webm");
    let progress_hits = Arc::new(AtomicUsize::new(0));
    let hits_clone = progress_hits.clone();
    trim_webm(&ffmpeg, &src_webm, &trimmed_webm, 0.5, 1.5, true, false, move |_| {
        hits_clone.fetch_add(1, Ordering::Relaxed);
    })
    .expect("trim_webm");
    assert!(trimmed_webm.is_file());
    assert!(progress_hits.load(Ordering::Relaxed) >= 1);

    let trimmed_pts = get_video_frame_pts(&ffmpeg, &trimmed_webm);
    assert!(
        trimmed_pts.len() >= 18 && trimmed_pts.len() <= 30,
        "expected ~24 trimmed frames, got {}",
        trimmed_pts.len()
    );

    let sliced = slice_frame_table(&table, &orig_pts, &trimmed_pts, 0.5);
    assert!(sliced.len() >= 18);
    let counts = count_frame_table(&sliced);
    assert_eq!(counts.uncaptured, 0);
    assert_eq!(counts.misaligned, 0);

    let new_id = db
        .insert_media_full(
            &trimmed_webm.to_string_lossy(),
            1_760_000_000_000,
            None,
            Some("Trimmed E2E"),
            Some(10.5),
            None,
            Some(320),
            Some(180),
            None,
            "video",
            Some(1.0),
            Some(24.0),
            None,
            ImageSource::Capture,
        )
        .unwrap();
    db.save_video_frames_and_counts(new_id, &sliced, counts, None)
        .unwrap();

    let bases = vec![db.paths.captures_dir.clone(), db.paths.thumbnails_dir.clone()];
    let (clip_frames, _) = db.get_clip_frames(new_id, &ffmpeg, &bases);
    assert!(clip_frames.source_based);
    assert_eq!(clip_frames.pts.len(), sliced.len());
    assert_eq!(clip_frames.quality.len(), sliced.len());
}

#[test]
fn real_share_export_and_import_roundtrip_both_modes() {
    let tmp = tempfile::tempdir().unwrap();
    let ffmpeg = bundled_ffmpeg();
    let src_db = open_isolated_db(tmp.path(), "src-db");

    // Seed source DB with 1 PNG + 1 WebM (with frames + timesheet + manual & AI tags)
    let img_path = src_db.paths.captures_dir.join("2026-12").join("cap_1.png");
    let img_thumb = src_db.paths.thumbnails_dir.join("cap_1.jpg");
    write_test_png(&img_path, 320, 180);
    create_image_thumb(&img_path, &img_thumb).unwrap();

    let img_id = src_db
        .insert_media_full(
            &img_path.to_string_lossy(),
            1_700_000_001_000,
            None,
            Some("作画メモカット"),
            Some(42.5),
            Some("https://www.netflix.com/watch/999"),
            Some(320),
            Some(180),
            Some("煙のタイミング"),
            "image",
            None,
            None,
            Some(&img_thumb.to_string_lossy()),
            ImageSource::Capture,
        )
        .unwrap();
    src_db.add_tag(img_id, "作画", ImageTagSource::Manual).unwrap();
    src_db.add_tag(img_id, "1girl", ImageTagSource::Ai).unwrap();

    let vid_path = src_db.paths.captures_dir.join("2026-12").join("clip_1.webm");
    let vid_thumb = src_db.paths.thumbnails_dir.join("clip_1.png");
    generate_test_webm(&ffmpeg, &vid_path, "1.0");
    extract_video_thumb(&ffmpeg, &vid_path, &vid_thumb).unwrap();

    let vid_id = src_db
        .insert_media_full(
            &vid_path.to_string_lossy(),
            1_700_000_002_000,
            None,
            Some("クリップテスト"),
            Some(12.0),
            Some("https://abema.tv/video/episode/1"),
            Some(320),
            Some(180),
            None,
            "video",
            Some(1.0),
            Some(24.0),
            Some(&vid_thumb.to_string_lossy()),
            ImageSource::Capture,
        )
        .unwrap();
    src_db
        .add_tag(vid_id, "アクション", ImageTagSource::Manual)
        .unwrap();
    let sample_frames = vec![
        StoredFrame {
            media_time: 12.0,
            frame_index: 0,
            captured: true,
            verified: FrameVerify::Unknown,
            misaligned: false,
            after_seek: false,
            paused: false,
            unconfirmed: false,
            presented_frames: Some(1),
            anime_gap_missing: None,
        },
        StoredFrame {
            media_time: 12.0417,
            frame_index: 1,
            captured: true,
            verified: FrameVerify::Unknown,
            misaligned: false,
            after_seek: false,
            paused: false,
            unconfirmed: false,
            presented_frames: Some(2),
            anime_gap_missing: None,
        },
        StoredFrame {
            media_time: 12.0833,
            frame_index: 2,
            captured: true,
            verified: FrameVerify::Unknown,
            misaligned: false,
            after_seek: false,
            paused: false,
            unconfirmed: false,
            presented_frames: Some(3),
            anime_gap_missing: None,
        },
    ];
    src_db
        .save_video_frames_and_counts(vid_id, &sample_frames, count_frame_table(&sample_frames), None)
        .unwrap();
    src_db
        .save_timesheet(vid_id, r#"[[0,"1"],[2,"SYMBOL_TICK_1"]]"#)
        .unwrap();

    // Export share package on disk (metadata.jsonl + images/ + frames/)
    let share_dir = tmp.path().join("share-pkg");
    let images_dir = share_dir.join("images");
    let frames_dir = share_dir.join("frames");
    std::fs::create_dir_all(&images_dir).unwrap();
    std::fs::create_dir_all(&frames_dir).unwrap();

    let mut jsonl_lines = Vec::new();
    for id in [img_id, vid_id] {
        let row = src_db.get_image(id).unwrap().unwrap();
        let manual_tags: Vec<String> = src_db
            .get_image_tags(id)
            .unwrap()
            .into_iter()
            .filter(|t| t.source == ImageTagSource::Manual)
            .map(|t| t.name)
            .collect();
        let fname = Path::new(&row.filepath)
            .file_name()
            .unwrap()
            .to_string_lossy()
            .to_string();
        std::fs::copy(&row.filepath, images_dir.join(&fname)).unwrap();
        let thumb_name = row.thumb_path.as_deref().map(|tp| {
            let tn = Path::new(tp).file_name().unwrap().to_string_lossy().to_string();
            std::fs::copy(tp, images_dir.join(&tn)).unwrap();
            tn
        });
        let ftf = src_db.get_video_frames(id).map(|fr| {
            let name = format!("{fname}.frames.json");
            std::fs::write(frames_dir.join(&name), encode_frames(&fr)).unwrap();
            name
        });
        let ts = if ftf.is_some() {
            src_db.get_timesheet(id).unwrap()
        } else {
            None
        };
        let entry = build_share_entry(&row, manual_tags, fname, thumb_name, ftf, ts);
        jsonl_lines.push(serde_json::to_string(&entry).unwrap());
    }
    let metadata_path = share_dir.join("metadata.jsonl");
    std::fs::write(&metadata_path, jsonl_lines.join("\n")).unwrap();

    // Import into TWO fresh DBs: one in Restore mode, one in Receive mode
    let now_ms = 1_760_000_000_000i64;
    for (mode, db_name) in [
        (LibraryImportMode::Restore, "dst-restore"),
        (LibraryImportMode::Receive, "dst-receive"),
    ] {
        let dst_db = open_isolated_db(tmp.path(), db_name);
        let raw = std::fs::read_to_string(&metadata_path).unwrap();
        for line in raw.lines() {
            let ShareEntryParse::Ok(parsed) = parse_share_entry(line, now_ms, mode) else {
                panic!("expected ShareEntryParse::Ok for {line}");
            };
            let dest_media = dst_db.paths.captures_dir.join(&parsed.file);
            std::fs::copy(images_dir.join(&parsed.file), &dest_media).unwrap();
            let dest_thumb = parsed.thumb_file.as_ref().map(|tf| {
                let p = dst_db.paths.thumbnails_dir.join(tf);
                std::fs::copy(images_dir.join(tf), &p).unwrap();
                p.to_string_lossy().to_string()
            });
            let media_str = match parsed.media_type {
                shiori_lib::types::MediaType::Video => "video",
                shiori_lib::types::MediaType::Image => "image",
            };
            let new_id = dst_db
                .insert_media_full(
                    &dest_media.to_string_lossy(),
                    parsed.captured_at,
                    parsed.original_captured_at,
                    parsed.title.as_deref(),
                    parsed.current_time,
                    parsed.url.as_deref(),
                    parsed.width,
                    parsed.height,
                    parsed.memo.as_deref(),
                    media_str,
                    None,
                    parsed.fps,
                    dest_thumb.as_deref(),
                    parsed.source,
                )
                .unwrap();
            for tag in &parsed.tags {
                dst_db.add_tag(new_id, tag, ImageTagSource::Manual).unwrap();
            }
            if let Some(ref ftf) = parsed.frame_table_file {
                let raw_ft = std::fs::read_to_string(frames_dir.join(ftf)).unwrap();
                let frames = decode_frames(&raw_ft).expect("decode exported frames");
                let counts = count_frame_table(&frames);
                dst_db
                    .save_video_frames_and_counts(new_id, &frames, counts, parsed.ambiguous_frames)
                    .unwrap();
                if let Some(ref ts_raw) = parsed.timesheet_data {
                    let clean_ts = sanitize_timesheet_json_max_frame(ts_raw, frames.len());
                    dst_db.save_timesheet(new_id, &clean_ts).unwrap();
                }
            }
        }

        // Verify imported records
        let imported_img = dst_db.get_image(1).unwrap().unwrap();
        let imported_vid = dst_db.get_image(2).unwrap().unwrap();
        if mode == LibraryImportMode::Restore {
            assert_eq!(imported_img.captured_at.0, 1_700_000_001_000);
            assert_eq!(imported_img.source, ImageSource::Capture);
        } else {
            assert_eq!(imported_img.captured_at.0, now_ms);
            assert_eq!(imported_img.original_captured_at.map(|v| v.0), Some(1_700_000_001_000));
            assert_eq!(imported_img.source, ImageSource::Import);
        }
        // Manual tags survived, AI tag ("1girl") was excluded from share export
        let img_tags = dst_db.get_image_tags(1).unwrap();
        assert_eq!(img_tags.len(), 1);
        assert_eq!(img_tags[0].name, "作画");
        assert_eq!(img_tags[0].source, ImageTagSource::Manual);

        // Video frames & timesheet survived roundtrip
        assert_eq!(imported_vid.title.as_deref(), Some("クリップテスト"));
        assert_eq!(dst_db.get_video_frames(2).unwrap().len(), 3);
        assert_eq!(
            dst_db.get_timesheet(2).unwrap().as_deref(),
            Some(r#"[[0,"1"],[2,"SYMBOL_TICK_1"]]"#)
        );
    }
}

#[test]
fn real_capture_root_move_and_conflict_rollback_with_db() {
    let tmp = tempfile::tempdir().unwrap();
    let db = open_isolated_db(tmp.path(), "move-db");

    let old_root = db.paths.captures_dir.clone();
    let f1 = old_root.join("2026-12").join("cap_a.png");
    let f2 = old_root.join("2026-12").join("cap_b.png");
    write_test_png(&f1, 64, 64);
    write_test_png(&f2, 64, 64);

    let id1 = db
        .insert_media_full(
            &f1.to_string_lossy(),
            1_700_000_001_000,
            None,
            Some("A"),
            None,
            None,
            Some(64),
            Some(64),
            None,
            "image",
            None,
            None,
            None,
            ImageSource::Capture,
        )
        .unwrap();
    let id2 = db
        .insert_media_full(
            &f2.to_string_lossy(),
            1_700_000_002_000,
            None,
            Some("B"),
            None,
            None,
            Some(64),
            Some(64),
            None,
            "image",
            None,
            None,
            None,
            ImageSource::Capture,
        )
        .unwrap();

    // 1. Move cleanly into new_root
    let new_root = tmp.path().join("new-captures");
    std::fs::create_dir_all(&new_root).unwrap();
    let rows = vec![
        (id1, f1.to_string_lossy().to_string()),
        (id2, f2.to_string_lossy().to_string()),
    ];
    let targets = plan_capture_move(&rows, &[old_root.clone()], &new_root);
    assert_eq!(targets.len(), 2);

    let outcome = move_capture_files(
        &targets,
        |moved| {
            let pairs: Vec<(i64, String)> = moved
                .iter()
                .map(|m| (m.id, m.to.to_string_lossy().to_string()))
                .collect();
            db.set_image_paths(&pairs)
        },
        |_, _| {},
        || false,
        |_| true,
    );
    assert_eq!(
        outcome,
        MoveOutcome::Ok {
            moved: 2,
            missing: 0
        }
    );
    assert!(!f1.exists());
    assert!(!f2.exists());
    assert!(new_root.join("2026-12").join("cap_a.png").is_file());
    assert!(new_root.join("2026-12").join("cap_b.png").is_file());
    assert!(db
        .get_image(id1)
        .unwrap()
        .unwrap()
        .filepath
        .contains("new-captures"));

    // 2. Attempt move into conflict_root where cap_b.png already exists -> must roll back cap_a.png
    let conflict_root = tmp.path().join("conflict-captures");
    let existing = conflict_root.join("2026-12").join("cap_b.png");
    write_test_png(&existing, 16, 16);

    let moved_rows = vec![
        (id1, db.get_image(id1).unwrap().unwrap().filepath),
        (id2, db.get_image(id2).unwrap().unwrap().filepath),
    ];
    let conflict_targets = plan_capture_move(&moved_rows, &[new_root.clone()], &conflict_root);
    let conflict_outcome = move_capture_files(
        &conflict_targets,
        |_| panic!("commit must not run on conflict"),
        |_, _| {},
        || false,
        |_| true,
    );
    assert!(matches!(conflict_outcome, MoveOutcome::Conflict { .. }));
    // Partial copy cap_a.png rolled back, existing cap_b.png untouched, originals still intact!
    assert!(!conflict_root.join("2026-12").join("cap_a.png").exists());
    assert!(existing.is_file());
    assert!(new_root.join("2026-12").join("cap_a.png").is_file());
    assert!(new_root.join("2026-12").join("cap_b.png").is_file());
}

#[test]
fn real_matroska_bgra_pipe_preserves_exact_1ms_60fps_pts() {
    use shiori_lib::video::ffmpeg::{ffmpeg_command_low_priority, get_video_frame_pts};
    use shiori_lib::video::frames::find_frame_divergence;
    use shiori_lib::win32::wgc::MatroskaRawBgraWriter;
    use std::process::Stdio;

    let tmp = tempfile::tempdir().unwrap();
    let ffmpeg = bundled_ffmpeg();
    let out_webm = tmp.path().join("exact_60fps.webm");

    let w = 160u32;
    let h = 90u32;
    let mut child = ffmpeg_command_low_priority(&ffmpeg)
        .args([
            "-hide_banner",
            "-loglevel",
            "error",
            "-y",
            "-f",
            "matroska",
            "-i",
            "pipe:0",
            "-fps_mode",
            "passthrough",
            "-enc_time_base",
            "1/1000",
            "-pix_fmt",
            "yuv420p",
            "-c:v",
            "libvpx",
            "-deadline",
            "realtime",
            "-cpu-used",
            "12",
            "-threads",
            "2",
            "-b:v",
            "4000000",
            "-g",
            "10",
            "-an",
            &out_webm.to_string_lossy(),
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn ffmpeg");

    let stdin = child.stdin.take().unwrap();
    let base_ms = 1_797_414_000_000.0;
    // Simulate 30 frames at 60fps (16.667ms intervals) with realistic ±2ms jitter
    let offsets_ms: Vec<f64> = (0..30)
        .map(|i| (i as f64) * 16.667 + if i % 3 == 1 { 1.2 } else { 0.0 })
        .collect();
    let drawn_at: Vec<f64> = offsets_ms.iter().map(|o| base_ms + o).collect();

    {
        let mut writer = MatroskaRawBgraWriter::new(stdin, w, h).unwrap();
        let mut frame = vec![0u8; (w * h * 4) as usize];
        for (idx, &ts) in drawn_at.iter().enumerate() {
            let v = ((idx * 8) % 255) as u8;
            for px in frame.chunks_exact_mut(4) {
                px[0] = v;
                px[1] = 255 - v;
                px[2] = 128;
                px[3] = 255;
            }
            writer.write_frame(ts, &frame).unwrap();
        }
        writer.flush().unwrap();
    }

    let output = child.wait_with_output().unwrap();
    assert!(
        output.status.success(),
        "ffmpeg failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );

    let pts = get_video_frame_pts(&ffmpeg, &out_webm);
    assert_eq!(pts.len(), drawn_at.len(), "every captured frame must appear in webm");
    for (i, (&p, &off)) in pts.iter().zip(offsets_ms.iter()).enumerate() {
        let actual_ms = p * 1000.0;
        assert!(
            (actual_ms - off).abs() <= 1.5,
            "frame {i}: expected ~{off:.2}ms, got {actual_ms:.2}ms (40ms quantization regression!)"
        );
    }
    assert_eq!(
        find_frame_divergence(&drawn_at, &pts, None),
        drawn_at.len(),
        "drawn_at and decoded WebM PTS must have zero divergence"
    );
}
