mod clip;
mod jobs;
mod input;
pub mod display_clock;
pub mod ffmpeg;
pub mod frames;
mod gap_pictures;
pub mod held_frames;
#[cfg(debug_assertions)]
mod frame_diag;
#[cfg(debug_assertions)]
mod position_test;
mod pause;
pub mod recorder;
pub mod rematch;
pub mod replay;
pub(crate) mod still;
pub mod trim;

fn notify_audio_fallback(app: &tauri::AppHandle, lang: crate::types::Lang) {
    use crate::types::Lang;
    let message = match lang {
        Lang::Ja => "音声を結合できなかったため、映像のみ保存しました。",
        Lang::En => "Audio could not be combined with the video. The video was saved without sound.",
    };
    crate::system::window::emit_or_queue_notice(app, "warning", message, true);
}

/// Removes temporary recording/replay files automatically when dropped (including on `?` errors
/// and task panics) so large `.mkv`/`.pcm` artifacts never accumulate in `%TEMP%`.
pub(crate) struct TempFileGuard {
    paths: Vec<std::path::PathBuf>,
}

impl TempFileGuard {
    pub(crate) fn new(paths: impl IntoIterator<Item = std::path::PathBuf>) -> Self {
        Self {
            paths: paths.into_iter().collect(),
        }
    }
}

impl Drop for TempFileGuard {
    fn drop(&mut self) {
        for path in &self.paths {
            let _ = std::fs::remove_file(path);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn temp_file_guard_removes_files_on_early_error_return() {
        let dir = tempfile::tempdir().unwrap();
        let a = dir.path().join("a.mkv");
        let b = dir.path().join("b.pcm");
        std::fs::write(&a, b"video").unwrap();
        std::fs::write(&b, b"audio").unwrap();

        let res: Result<(), &str> = (|| {
            let _guard = TempFileGuard::new([a.clone(), b.clone()]);
            Err("simulated mux failure")
        })();
        assert!(res.is_err());
        assert!(!a.exists());
        assert!(!b.exists());
    }
}
