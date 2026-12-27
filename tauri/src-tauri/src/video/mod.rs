pub mod display_clock;
pub mod ffmpeg;
pub mod frames;
mod gap_pictures;
pub mod held_frames;
#[cfg(debug_assertions)]
mod frame_diag;
#[cfg(debug_assertions)]
mod position_test;
pub mod recorder;
pub mod rematch;
pub mod replay;
pub mod trim;

fn notify_audio_fallback(app: &tauri::AppHandle, lang: crate::types::Lang) {
    use crate::types::Lang;
    let message = match lang {
        Lang::Ja => "音声を結合できなかったため、映像のみ保存しました。",
        Lang::En => "Audio could not be combined with the video. The video was saved without sound.",
    };
    crate::system::window::emit_or_queue_notice(app, "warning", message, true);
}
