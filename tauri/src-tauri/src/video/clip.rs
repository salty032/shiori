//! Shared policy once either capture backend has selected its interval.
use super::{
    frames::{count_frame_table, fit_source_period_ms, match_frames, SourceFrame, StoredFrame},
    jobs::ClipJob,
    pause::PauseHistory,
    recorder::verify_clip_frames,
};
use crate::{
    browser::bridge::{CaptureTimecode, ExtensionBridge},
    capture::{
        pipeline::CaptureDoneEvent,
        recovery::Pending,
        thumb::{extract_video_thumb, thumb_path_for},
    },
    db::ShioriDb,
    system::diag_log::log_error,
    types::Lang,
};
use std::path::{Path, PathBuf};
use tauri::{AppHandle, Emitter, Manager};

pub(super) struct Timeline {
    pub fps: Option<f64>,
    pub start: Option<f64>,
    pub table: Option<Vec<StoredFrame>>,
}

/// A manual request samples the start, a replay request samples the end.
/// Use that difference only if the table cannot supply the actual first time.
pub(super) enum Position {
    Start(Option<f64>),
    End(Option<f64>, f64),
    Still(Option<f64>),
}

pub(super) fn timeline(
    source: &[SourceFrame],
    drawn: &[f64],
    pauses: Option<&PauseHistory>,
    position: Position,
    period_hint: Option<f64>,
) -> Timeline {
    if let Position::Still(start) = position {
        return Timeline {
            fps: None,
            start,
            table: None,
        };
    }
    let fps = super::input::fps_from_period(fit_source_period_ms(source))
        .or_else(|| super::input::fps_from_period(period_hint))
        .map(|f| (f * 1000.).round() / 1000.);
    let mut table = match_frames(source, drawn, None);
    if let (Some(rows), Some(history)) = (&mut table, pauses) {
        history.mark(rows, drawn);
    }
    let start = table
        .as_ref()
        .and_then(|rows| rows.first())
        .map(|f| f.media_time)
        .filter(|t| t.is_finite() && *t >= 0.)
        .or_else(|| match position {
            Position::Start(t) | Position::Still(t) => t,
            Position::End(t, duration) => t.map(|t| (t - duration).max(0.)),
        })
        .filter(|t| t.is_finite() && *t >= 0.);
    Timeline { fps, start, table }
}

impl Timeline {
    pub fn pending(
        &self,
        file: PathBuf,
        captured_at: i64,
        tc: Option<&CaptureTimecode>,
        size: (u32, u32),
        duration: f64,
    ) -> Pending {
        Pending {
            file,
            captured_at,
            title: tc
                .map(|t| t.title.trim().to_owned())
                .filter(|s| !s.is_empty()),
            url: tc.and_then(|t| t.url.clone()),
            current_time: self.start,
            width: size.0 as i32,
            height: size.1 as i32,
            duration: Some(duration),
            fps: self.fps,
            recording: None,
            frames: self
                .table
                .as_deref()
                .filter(|rows| !rows.is_empty())
                .map(super::frames::encode_frames),
        }
    }
}
pub(super) struct SavedClip {
    verification: crate::db::ClipVerification,
    id: i64,
    final_path: PathBuf,
    thumb_path: Option<PathBuf>,
    pub pictures: Pictures,
    table: Vec<StoredFrame>,
    duration_sec: f64,
}

pub(super) struct Pictures {
    pub drawn_at: Vec<f64>,
    pub signatures: Vec<Vec<u8>>,
    pub source: Vec<SourceFrame>,
}

impl SavedClip {
    pub fn id(&self) -> i64 {
        self.id
    }
    pub fn register(
        app: &AppHandle,
        lang: Lang,
        db: &ShioriDb,
        ff: &Path,
        pending: Pending,
        journal: std::io::Result<PathBuf>,
        pictures: Pictures,
        table: Option<Vec<StoredFrame>>,
        thumb_ext: &str,
    ) -> Result<Self, String> {
        let thumb = thumb_path_for(&db.paths, &pending.file, thumb_ext);
        let thumb_path = extract_video_thumb(ff, &pending.file, &thumb)
            .is_ok()
            .then_some(thumb);
        let thumb_str = thumb_path.as_ref().map(|p| p.to_string_lossy());
        let (id, verification) = db.register_verifying_clip(|| {
            pending.commit(app, lang, db, thumb_str.as_deref(), journal)
        })?;
        Ok(Self {
            verification,
            id,
            final_path: pending.file,
            thumb_path,
            pictures,
            table: table.unwrap_or_default(),
            duration_sec: pending.duration.unwrap_or_default(),
        })
    }
}

pub(super) enum Kind {
    Manual(String),
    Replay,
}

pub(super) struct Completion {
    pub app: AppHandle,
    pub db: ShioriDb,
    pub bridge: ExtensionBridge,
    pub ffmpeg_path: PathBuf,
    pub lang: Lang,
    pub notify_clip: bool,
    pub kind: Kind,
    pub job: ClipJob,
}

impl Completion {
    pub fn finish(self, result: Result<SavedClip, String>) {
        let Self {
            app,
            db,
            bridge,
            ffmpeg_path,
            lang,
            notify_clip,
            kind,
            job,
        } = self;
        let clip = match result {
            Ok(clip) => clip,
            Err(err) => {
                log_error(&format!("[clip] save failed: {err}"));
                bridge.send_watching_notice(
                    &app,
                    "error",
                    match (&kind, lang) {
                        (Kind::Manual(_), Lang::Ja) => "録画の保存に失敗しました",
                        (Kind::Manual(_), Lang::En) => "Could not save the recording",
                        (Kind::Replay, Lang::Ja) => "リプレイの保存に失敗しました",
                        (Kind::Replay, Lang::En) => "Could not save the replay",
                    },
                    false,
                );
                return;
            }
        };
        let _ = app.emit(
            "shiori://capture",
            CaptureDoneEvent {
                id: Some(clip.id),
                image_path: clip.final_path.to_string_lossy().to_string(),
            },
        );
        if let Some(ref thumb) = clip.thumb_path {
            if let Some(state) = app.try_state::<crate::commands::AppState>() {
                crate::capture::tagger::spawn_auto_tag(
                    app.clone(),
                    db.clone(),
                    state.tagger.clone(),
                    clip.id,
                    thumb.clone(),
                    false,
                );
            }
        }

        let initial_missed = count_frame_table(&clip.table).uncaptured;
        let notify = notify_clip || matches!(&kind,Kind::Manual(notes) if !notes.is_empty());
        let duration = format_clip_duration(clip.duration_sec);
        let checking = notify.then(|| kind.notice(lang, &duration, Status::Checking));
        let done = move |bridge: &ExtensionBridge, verified: Option<i32>| {
            if notify {
                let status = Status::Done {
                    missed: verified.unwrap_or(initial_missed),
                    confirmed: verified.is_some(),
                };
                bridge.send_browser_notice("success", kind.notice(lang, &duration, status));
            }
        };
        if clip.table.is_empty() || clip.pictures.source.is_empty() {
            done(&bridge, None);
            return;
        }
        if let Some(message) = checking {
            bridge.send_browser_notice_pending("success", message, true);
        }
        tauri::async_runtime::spawn_blocking(move || {
            let _job = job;
            let _verification = clip.verification;
            let missed = verify_clip_frames(
                &app,
                &db,
                &ffmpeg_path,
                clip.id,
                &clip.final_path,
                &clip.table,
                Some(&clip.pictures.drawn_at),
                Some(&clip.pictures.signatures),
                &clip.pictures.source,
            );
            done(&bridge, missed);
        });
    }
}

fn format_clip_duration(seconds: f64) -> String {
    let s = seconds.floor().max(0.0) as u64;
    format!("{}:{:02}", s / 60, s % 60)
}

enum Status {
    Checking,
    Done { missed: i32, confirmed: bool },
}

impl Kind {
    fn notice(&self, lang: Lang, duration: &str, status: Status) -> String {
        let (label, notes) = match (self, lang) {
            (Kind::Manual(notes), Lang::Ja) => ("録画を保存しました", notes.as_str()),
            (Kind::Manual(notes), Lang::En) => ("Recording saved", notes.as_str()),
            (Kind::Replay, Lang::Ja) => ("リプレイを保存しました", ""),
            (Kind::Replay, Lang::En) => ("Replay saved", ""),
        };
        let detail = match (lang, status) {
            (Lang::Ja, Status::Checking) => "・撮り逃し 確認中".to_string(),
            (Lang::En, Status::Checking) => ", missed frames: checking".to_string(),
            (Lang::Ja, Status::Done { missed, .. }) if missed > 0 => {
                format!("・撮り逃し {missed}コマ")
            }
            (Lang::En, Status::Done { missed, .. }) if missed > 0 => {
                format!(", missed frames: {missed}")
            }
            (
                Lang::Ja,
                Status::Done {
                    confirmed: true, ..
                },
            ) => "・撮り逃し なし".to_string(),
            (
                Lang::En,
                Status::Done {
                    confirmed: true, ..
                },
            ) => ", missed frames: none".to_string(),
            _ => String::new(),
        };
        match lang {
            Lang::Ja => format!("{label}（{duration}{notes}{detail}）"),
            Lang::En => format!("{label} ({duration}{notes}{detail})"),
        }
    }
}

#[derive(Debug, PartialEq)]
enum AudioWarning {
    VideoOnly,
    Interrupted,
}

// FFmpeg pads short audio with silence, so mux success alone cannot prove completeness.
fn audio_warning(
    muxed: bool,
    audio: Option<&crate::win32::wasapi::WasapiRecordingResult>,
    init_failed: bool,
    already_warned: bool,
) -> Option<AudioWarning> {
    if muxed {
        return audio
            .is_some_and(|a| a.interrupted)
            .then_some(AudioWarning::Interrupted);
    }
    (audio.is_some_and(|a| a.total_bytes > 0) || (init_failed && !already_warned))
        .then_some(AudioWarning::VideoOnly)
}

pub(super) fn report_audio(
    app: &AppHandle,
    lang: Lang,
    muxed: bool,
    audio: Option<&crate::win32::wasapi::WasapiRecordingResult>,
    failed: bool,
    warned: bool,
) {
    let message = match audio_warning(muxed, audio, failed, warned) {
        None => return,
        Some(AudioWarning::VideoOnly) if audio.is_some_and(|a| a.total_bytes > 0) => {
            return super::notify_audio_fallback(app, lang)
        }
        Some(AudioWarning::VideoOnly) => match lang {
            Lang::Ja => "ブラウザ音声を取得できなかったため、映像のみ保存しました。",
            Lang::En => "Browser audio was unavailable. The video was saved without sound.",
        },
        Some(AudioWarning::Interrupted) => match lang {
            Lang::Ja => {
                "録画中に音声の記録が途切れました。映像と、録れた部分の音声を保存しました。"
            }
            Lang::En => {
                "Audio recording was interrupted. The video was saved with the available audio."
            }
        },
    };
    crate::system::window::emit_or_queue_notice(app, "warning", message, true);
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn saved_clip_notice_uses_whole_seconds_like_the_library() {
        for (seconds, expected) in [
            (0.999, "0:00"),
            (1.0, "0:01"),
            (9.5, "0:09"),
            (9.999, "0:09"),
            (10.0, "0:10"),
            (29.999, "0:29"),
            (30.0, "0:30"),
        ] {
            assert_eq!(format_clip_duration(seconds), expected, "{seconds}");
        }
    }

    #[test]
    fn audio_warning_distinguishes_partial_audio_from_video_only() {
        use AudioWarning::*;
        let mut audio = crate::win32::wasapi::WasapiRecordingResult {
            pcm_path: PathBuf::new(),
            sample_rate: 48_000,
            channels: 2,
            total_bytes: 800,
            interrupted: false,
        };
        assert_eq!(audio_warning(true, Some(&audio), false, false), None);
        audio.interrupted = true;
        assert_eq!(
            audio_warning(true, Some(&audio), false, false),
            Some(Interrupted)
        );
        assert_eq!(
            audio_warning(false, Some(&audio), false, false),
            Some(VideoOnly)
        );
        assert_eq!(audio_warning(false, None, true, false), Some(VideoOnly));
        assert_eq!(audio_warning(false, None, true, true), None);
        assert_eq!(audio_warning(false, None, false, false), None);
    }

    #[test]
    fn same_reports_produce_same_clip_for_both_modes() {
        for count in [12, 60] {
            let mut reports = Vec::new();
            let mut drawn = Vec::new();
            for i in 0..count {
                let time = 1000. + (i as f64) * 1000. / 24.;
                let msg = crate::browser::ws_server::ExtensionMessage::Frame {
                    source: crate::browser::ws_server::TabSource {
                        client: 7,
                        tab: Some(1),
                    },
                    media_time: 5. + (i as f64) / 24.,
                    display_at: time,
                    presented_at: Some(time - 1.),
                    called_at: Some(time + 1.),
                    presented_frames: Some(i as f64),
                    seek_id: Some(1),
                    thumb: None,
                };
                let (source, report) = super::super::input::frame_report(msg).unwrap();
                assert_eq!(source.client, 7);
                assert_eq!(report.called_at, Some(time + 1.));
                reports.push(report);
                drawn.push(time + 3.);
            }
            let duration = count as f64 / 24.;
            let mut results = vec![];
            for pos in [Position::Start(Some(4.)), Position::End(Some(9.), duration)] {
                let meta = timeline(
                    &reports,
                    &drawn,
                    None,
                    pos,
                    Some(1000. / if count == 12 { 24. } else { 30. }),
                );
                let data = meta.pending("sample.mp4".into(), 1, None, (1280, 720), duration);
                assert_eq!(data.fps, Some(24.));
                assert_eq!(data.current_time, Some(5.));
                assert!(data.frames.is_some());
                results.push(data.frames);
            }
            assert_eq!(results[0], results[1]);
        }
    }

    #[test]
    fn no_reports_respect_sample_time_and_never_assign_fps_to_a_pause() {
        for position in [
            Position::Start(Some(5.)),
            Position::End(Some(8.), 3.),
            Position::Still(Some(5.)),
        ] {
            let meta = timeline(&[], &[], None, position, None);
            assert_eq!(meta.start, Some(5.));
            assert_eq!(meta.fps, None);
            assert!(meta.table.is_none());
        }
        assert_eq!(
            timeline(&[], &[], None, Position::Still(Some(2.)), Some(40.)).fps,
            None
        );
    }

    #[test]
    fn both_modes_distinguish_unverified_from_zero_misses() {
        for kind in [Kind::Manual(String::new()), Kind::Replay] {
            let message = |confirmed| {
                kind.notice(
                    Lang::Ja,
                    "0:10",
                    Status::Done {
                        missed: 0,
                        confirmed,
                    },
                )
            };
            assert!(!message(false).contains("撮り逃し なし"));
            assert!(message(true).contains("撮り逃し なし"));
        }
    }
}
