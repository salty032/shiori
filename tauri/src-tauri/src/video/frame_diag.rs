//! Dev builds only: keeps the clocks and matching inputs so a wrong frame can be traced back
//! afterwards. Same file format and environment variable as the Electron version
//! (`app/src/main/video/frame-correspondence-diag.ts`), so `app/scripts/frame-test.cjs` reads both.
//! Evidence only: nothing here touches the frame table, the DB or the UI.
use base64::{engine::general_purpose::STANDARD, Engine};
use std::path::{Path, PathBuf};

use super::frames::{SourceFrame, StoredFrame};

const DIR_ENV: &str = "SHIORI_FRAME_DIAGNOSTICS_DIR";
/// A file can be several MB, so the default folder must not grow without limit.
const MAX_KEPT: usize = 40;

pub(super) struct Recording<'a> {
    pub image_id: i64,
    pub drawn_at: &'a [f64],
    pub pts: &'a [f64],
    pub signatures: &'a [Vec<u8>],
    pub signature_mode: &'a str,
    /// The table as saved right after recording, before pictures are used to correct it.
    pub table: &'a [StoredFrame],
    pub source: &'a [SourceFrame],
    pub video_path: &'a Path,
}

/// Writes to `SHIORI_FRAME_DIAGNOSTICS_DIR`, or to `<data dir>/logs/frame-diag` keeping the newest
/// files only. A folder chosen by the developer is never cleaned up.
pub(super) fn write(data_dir: &Path, recording: &Recording) -> std::io::Result<PathBuf> {
    match std::env::var_os(DIR_ENV).filter(|dir| !dir.is_empty()) {
        Some(dir) => write_to(Path::new(&dir), recording),
        None => {
            let dir = data_dir.join("logs").join("frame-diag");
            let file = write_to(&dir, recording)?;
            prune(&dir);
            Ok(file)
        }
    }
}

fn write_to(dir: &Path, r: &Recording) -> std::io::Result<PathBuf> {
    std::fs::create_dir_all(dir)?;
    let now = chrono::Utc::now();
    let body = serde_json::json!({
        "schemaVersion": 1,
        "createdAt": now.to_rfc3339(),
        "imageId": r.image_id,
        "units": {
            "drawnAt": "epoch-ms",
            "pts": "seconds",
            "source": "mediaTime seconds, displayAt/presentedAt/calledAt epoch-ms",
        },
        "context": { "appVersion": env!("CARGO_PKG_VERSION") },
        "drawnAt": r.drawn_at,
        "pts": r.pts,
        // Preserve the exact rematch input, including a possible count mismatch
        // with drawnAt. Re-decoding the movie can change the chosen picture.
        "signatureMode": r.signature_mode,
        "signatures": r.signatures.iter().map(|image| STANDARD.encode(image)).collect::<Vec<_>>(),
        "table": r.table.iter().map(|f| serde_json::json!({
            "mediaTime": f.media_time,
            "frameIndex": f.frame_index,
            "captured": f.captured,
            "presentedFrames": f.presented_frames,
        })).collect::<Vec<_>>(),
        "videoPath": r.video_path.to_string_lossy(),
        "source": r.source.iter().map(|f| serde_json::json!({
            "mediaTime": f.media_time,
            "displayAt": f.display_at,
            "presentedAt": f.presented_at,
            "calledAt": f.called_at,
            "seekId": f.seek_id,
            "presentedFrames": f.presented_frames,
            "thumb": f.thumb,
        })).collect::<Vec<_>>(),
    });
    let file = dir.join(format!(
        "frame-{}-{}-{}.json",
        r.image_id,
        now.timestamp_millis(),
        uuid::Uuid::new_v4()
    ));
    std::fs::write(&file, body.to_string())?;
    Ok(file)
}

/// `frame-<image id>-<epoch ms>-<uuid>.json`; anything else in the folder is left alone.
fn stamp(name: &str) -> Option<i64> {
    let mut parts = name.strip_prefix("frame-")?.strip_suffix(".json")?.splitn(3, '-');
    parts.next()?.parse::<i64>().ok()?;
    let at = parts.next()?.parse().ok()?;
    parts.next()?;
    Some(at)
}

fn prune(dir: &Path) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let mut files: Vec<(i64, PathBuf)> = entries
        .flatten()
        .filter_map(|e| Some((stamp(e.file_name().to_str()?)?, e.path())))
        .collect();
    files.sort();
    let extra = files.len().saturating_sub(MAX_KEPT);
    for (_, path) in &files[..extra] {
        let _ = std::fs::remove_file(path);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn source(
        media_time: f64,
        display_at: f64,
        presented_at: Option<f64>,
        called_at: Option<f64>,
    ) -> SourceFrame {
        SourceFrame {
            media_time,
            display_at,
            presented_at,
            called_at,
            seek_id: Some(1),
            presented_frames: Some(7),
            thumb: None,
        }
    }

    #[test]
    fn keeps_the_clocks_in_the_format_the_frame_test_tool_reads() {
        let dir = tempfile::tempdir().unwrap();
        let source = [
            source(1.0, 1000.0, Some(983.5), Some(985.0)),
            source(1.042, 1042.0, None, None),
        ];
        let file = write_to(dir.path(), &Recording {
            image_id: 12,
            drawn_at: &[1003.0, 1045.0],
            pts: &[0.0, 0.042],
            signatures: &[vec![1; 1024], vec![2; 1024]],
            signature_mode: "fast",
            table: &[],
            source: &source,
            video_path: Path::new("C:/clips/a.mp4"),
        })
        .unwrap();
        assert!(stamp(file.file_name().unwrap().to_str().unwrap()).is_some());
        let saved: serde_json::Value =
            serde_json::from_slice(&std::fs::read(file).unwrap()).unwrap();
        assert_eq!(saved["schemaVersion"], 1);
        assert_eq!(
            saved["units"]["source"],
            "mediaTime seconds, displayAt/presentedAt/calledAt epoch-ms"
        );
        assert_eq!(saved["drawnAt"], serde_json::json!([1003.0, 1045.0]));
        assert_eq!(saved["pts"], serde_json::json!([0.0, 0.042]));
        assert_eq!(saved["source"][0]["presentedAt"], 983.5);
        assert_eq!(saved["source"][0]["calledAt"], 985.0);
        assert_eq!(saved["source"][1]["displayAt"], 1042.0);
        assert!(saved["source"][1]["presentedAt"].is_null());
        assert!(saved["source"][1]["calledAt"].is_null());
        assert!(saved["source"][1]["thumb"].is_null());
        assert_eq!(saved["videoPath"], "C:/clips/a.mp4");
    }

    #[test]
    fn preserves_matching_images_in_file_order_even_when_capture_counts_differ() {
        let dir = tempfile::tempdir().unwrap();
        let signatures = [vec![0; 1024], (0..1024).map(|i| i as u8).collect()];
        for mode in ["fast", "decode"] {
            let drawn = [1003.0, 1045.0, 1087.0];
            let file = write_to(dir.path(), &Recording {
                image_id: 12,
                drawn_at: if mode == "fast" { &drawn[..2] } else { &drawn },
                pts: &[0.0, 0.042],
                signatures: &signatures,
                signature_mode: mode,
                table: &[],
                source: &[],
                video_path: Path::new("clip.mp4"),
            }).unwrap();
            let saved: serde_json::Value = serde_json::from_slice(&std::fs::read(file).unwrap()).unwrap();
            assert_eq!(saved["signatureMode"], mode);
            let images: Vec<_> = saved["signatures"].as_array().unwrap().iter()
                .map(|s| STANDARD.decode(s.as_str().unwrap()).unwrap()).collect();
            assert_eq!(images, signatures);
        }
    }

    #[test]
    fn keeps_only_the_newest_recordings_and_leaves_other_files_alone() {
        let dir = tempfile::tempdir().unwrap();
        for i in 0..MAX_KEPT + 3 {
            // Larger ids on older files: the time decides, not the id.
            let name = format!("frame-{}-{}-x.json", 900 - i, 1000 + i);
            std::fs::write(dir.path().join(name), "{}").unwrap();
        }
        std::fs::write(dir.path().join("note.json"), "{}").unwrap();
        prune(dir.path());
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), MAX_KEPT + 1);
        assert!(!dir.path().join("frame-898-1002-x.json").exists());
        assert!(dir.path().join("frame-897-1003-x.json").exists());
        assert!(dir.path().join("note.json").exists());
    }
}
