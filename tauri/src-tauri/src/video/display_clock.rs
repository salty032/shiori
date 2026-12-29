//! Chooses pictures from the clocks alone, for video whose pictures the browser cannot read (DRM).
//!
//! The delay between "the browser showed frame j" and "the recording got its picture" differs per
//! PC and per capture method, so it is measured from the recording itself:
//! 1. Capture times minus display times give the delay, but only modulo one frame.
//! 2. The browser never shows frames at a perfectly even pace, and the recording inherits the same
//!    unevenness. Only the right number of whole frames makes the two sequences of intervals agree.
use super::frames::{starts_segment, SourceFrame, StoredFrame};

/// Pictures cannot arrive before they are shown; the display time itself is off by a few ms.
const EARLIEST_MS: f64 = -5.0;
/// The unevenness repeats every three frames on common displays, so three frames late looks the
/// same as on time. Two whole frames (80ms at 24fps) is far beyond any delay seen so far.
const MAX_WHOLE_FRAMES: usize = 2;
/// How much better the best number of whole frames has to agree than the runner-up.
const MIN_AGREEMENT_LEAD: f64 = 0.15;
/// 1 = every picture arrives with the same delay, 0 = no common delay at all.
const MIN_CONCENTRATION: f64 = 0.3;
const MIN_SAMPLES: usize = 20;
/// Longer intervals are lost reports or a stalled picture, not the pace of the video.
const MAX_INTERVAL_FRAMES: f64 = 1.9;

#[derive(Debug, Clone, Copy)]
pub struct DisplayClock {
    pub delay_ms: f64,
    /// Lead of the chosen number of whole frames over the runner-up.
    pub lead: f64,
    pub concentration: f64,
}

impl DisplayClock {
    /// False when the recording does not show how many whole frames late it is.
    pub fn is_certain(&self) -> bool {
        self.lead >= MIN_AGREEMENT_LEAD
    }
}

fn nearest(sorted: &[f64], value: f64) -> usize {
    let after = sorted.partition_point(|&v| v < value);
    if after == 0 {
        return 0;
    }
    if after == sorted.len() || value - sorted[after - 1] <= sorted[after] - value {
        after - 1
    } else {
        // Of frames shown at the same moment only the last one stayed on screen.
        sorted.partition_point(|&v| v <= sorted[after]) - 1
    }
}

/// Display times in report order. Around a seek a report can be stamped a few ms before the one
/// in front of it; such a frame is taken as shown together with its predecessor. A larger step
/// back means the clock itself cannot be used.
fn display_times(frames: &[SourceFrame], period_ms: f64) -> Option<Vec<f64>> {
    let mut latest = f64::NEG_INFINITY;
    frames
        .iter()
        .map(|f| {
            if !f.display_at.is_finite() || f.display_at < latest - period_ms / 2.0 {
                return None;
            }
            latest = latest.max(f.display_at);
            Some(latest)
        })
        .collect()
}

fn correlation(pairs: &[(f64, f64)]) -> Option<f64> {
    if pairs.len() < MIN_SAMPLES {
        return None;
    }
    let n = pairs.len() as f64;
    let (ma, mb) = (
        pairs.iter().map(|p| p.0).sum::<f64>() / n,
        pairs.iter().map(|p| p.1).sum::<f64>() / n,
    );
    let (mut ab, mut aa, mut bb) = (0.0, 0.0, 0.0);
    for (a, b) in pairs {
        ab += (a - ma) * (b - mb);
        aa += (a - ma) * (a - ma);
        bb += (b - mb) * (b - mb);
    }
    // Perfectly even intervals carry no information about whole frames.
    (aa > 1e-6 && bb > 1e-6).then(|| ab / (aa * bb).sqrt())
}

/// `frames` must already have duplicate reports collapsed.
pub fn measure(frames: &[SourceFrame], drawn_at: &[f64], period_ms: f64) -> Option<DisplayClock> {
    if frames.len() < MIN_SAMPLES || drawn_at.len() < MIN_SAMPLES || !(period_ms > 0.0) {
        return None;
    }
    let shown = display_times(frames, period_ms)?;
    let turn = std::f64::consts::TAU / period_ms;
    let (mut cos, mut sin, mut count) = (0.0, 0.0, 0usize);
    for &at in drawn_at {
        let late = at - shown[nearest(&shown, at)];
        if late.abs() < period_ms {
            cos += (late * turn).cos();
            sin += (late * turn).sin();
            count += 1;
        }
    }
    if count < MIN_SAMPLES {
        return None;
    }
    let concentration = cos.hypot(sin) / count as f64;
    if concentration < MIN_CONCENTRATION {
        return None;
    }
    let within_one_frame = (sin.atan2(cos) / turn - EARLIEST_MS).rem_euclid(period_ms) + EARLIEST_MS;

    let paired: Vec<Option<usize>> = drawn_at
        .iter()
        .map(|&at| {
            let j = nearest(&shown, at - within_one_frame);
            ((shown[j] + within_one_frame - at).abs() < period_ms / 2.0).then_some(j)
        })
        .collect();
    let longest = period_ms * MAX_INTERVAL_FRAMES;
    let agreement = |whole_frames: usize| {
        let pairs: Vec<(f64, f64)> = (1..drawn_at.len())
            .filter_map(|i| {
                let j = paired[i]?;
                if paired[i - 1]? + 1 != j || j < whole_frames + 1 {
                    return None;
                }
                let j = j - whole_frames;
                if starts_segment(&frames[j - 1], &frames[j]) {
                    return None;
                }
                let recorded = drawn_at[i] - drawn_at[i - 1];
                let displayed = shown[j] - shown[j - 1];
                (recorded < longest && displayed < longest).then_some((recorded, displayed))
            })
            .collect();
        correlation(&pairs)
    };
    let mut ranked: Vec<(f64, usize)> = (0..=MAX_WHOLE_FRAMES)
        .map(|n| (agreement(n).unwrap_or(-1.0), n))
        .collect();
    // On a tie the smaller delay stays first.
    ranked.sort_by(|a, b| b.0.total_cmp(&a.0));
    Some(DisplayClock {
        delay_ms: within_one_frame + ranked[0].1 as f64 * period_ms,
        lead: ranked[0].0 - ranked[1].0,
        concentration,
    })
}

/// One row per source frame between the first and the last one that got a picture. Each picture
/// belongs to the frame shown closest to it; a frame without one repeats the previous picture and
/// is marked as not captured.
pub fn pick(
    frames: &[SourceFrame],
    drawn_at: &[f64],
    period_ms: f64,
    delay_ms: f64,
) -> Vec<StoredFrame> {
    let shown = match display_times(frames, period_ms) {
        Some(shown) if !shown.is_empty() => shown,
        _ => return Vec::new(),
    };
    let mut picture: Vec<Option<(f64, usize)>> = vec![None; frames.len()];
    for (i, &at) in drawn_at.iter().enumerate() {
        let j = nearest(&shown, at - delay_ms);
        let off = (shown[j] + delay_ms - at).abs();
        if off < period_ms / 2.0 && picture[j].map_or(true, |(best, _)| off < best) {
            picture[j] = Some((off, i));
        }
    }
    let (Some(first), Some(last)) = (
        picture.iter().position(Option::is_some),
        picture.iter().rposition(Option::is_some),
    ) else {
        return Vec::new();
    };
    let mut previous = 0;
    (first..=last)
        .map(|j| {
            let found = picture[j].map(|(_, i)| i);
            previous = found.unwrap_or(previous);
            StoredFrame {
                media_time: frames[j].media_time,
                frame_index: previous,
                captured: found.is_some(),
                verified: super::frames::FrameVerify::Unknown,
                misaligned: false,
                after_seek: j > first && starts_segment(&frames[j - 1], &frames[j]),
                paused: false,
                unconfirmed: false,
                presented_frames: frames[j].presented_frames,
                anime_gap_missing: None,
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const PERIOD: f64 = 1000.0 / 24.0;

    /// 24fps on a 60Hz-like display: the pace is uneven, with some extra jitter that never repeats.
    fn shown_at(j: usize) -> f64 {
        j as f64 * PERIOD + [0.0, 4.0, -3.0][j % 3] + ((j * j * 7) % 11) as f64 * 0.4
    }

    fn report(j: usize, display_at: f64) -> SourceFrame {
        SourceFrame {
            media_time: j as f64 / 24.0,
            display_at,
            presented_at: None,
            called_at: None,
            seek_id: Some(1),
            presented_frames: Some(j as i64),
            thumb: None,
        }
    }

    fn reports(count: usize) -> Vec<SourceFrame> {
        (0..count).map(|j| report(j, shown_at(j))).collect()
    }

    /// Fails when any picture other than `expected(j)` is attached to frame j.
    fn assert_pictures(rows: &[StoredFrame], expected: impl Fn(usize) -> Option<usize>) {
        for row in rows {
            let j = (row.media_time * 24.0).round() as usize;
            match expected(j) {
                Some(i) => assert_eq!((row.captured, row.frame_index), (true, i), "frame {j}"),
                None => assert!(!row.captured, "frame {j} has no picture of its own"),
            }
        }
    }

    #[test]
    fn finds_the_delay_of_this_recording_and_picks_that_picture() {
        let frames = reports(120);
        // 50ms is more than one whole frame late.
        for delay in [1.0, 9.0, 22.0, 34.0, 50.0] {
            let drawn: Vec<f64> = (0..120).map(|j| shown_at(j) + delay).collect();
            let clock = measure(&frames, &drawn, PERIOD).unwrap();
            // An uneven pace biases the average by a few ms, far less than the half frame that
            // decides between two pictures.
            assert!((clock.delay_ms - delay).abs() < 3.0, "{delay}: {clock:?}");
            assert!(clock.is_certain(), "{delay}: {clock:?}");
            let rows = pick(&frames, &drawn, PERIOD, clock.delay_ms);
            assert_eq!(rows.len(), 120);
            assert_pictures(&rows, Some);
        }
    }

    #[test]
    fn a_perfectly_even_pace_is_reported_as_uncertain() {
        let frames: Vec<_> = (0..120).map(|j| report(j, j as f64 * PERIOD)).collect();
        let drawn: Vec<f64> = (0..120).map(|j| j as f64 * PERIOD + 9.0).collect();
        let certain = measure(&frames, &drawn, PERIOD).is_some_and(|c| c.is_certain());
        assert!(!certain);
    }

    #[test]
    fn a_missing_picture_is_marked_and_does_not_shift_the_following_frames() {
        let frames = reports(120);
        let drawn: Vec<f64> = (0..120).filter(|&j| j != 60).map(|j| shown_at(j) + 9.0).collect();
        let clock = measure(&frames, &drawn, PERIOD).unwrap();
        let rows = pick(&frames, &drawn, PERIOD, clock.delay_ms);
        assert_eq!(rows.len(), 120);
        assert_pictures(&rows, |j| match j {
            60 => None,
            j if j > 60 => Some(j - 1),
            j => Some(j),
        });
    }

    /// Seen in three of the recordings with known answers: around a seek one report is stamped
    /// about 2ms before the previous one. That must not discard the whole recording.
    #[test]
    fn a_report_stamped_slightly_before_the_previous_one_does_not_discard_the_recording() {
        let mut frames = reports(120);
        let before_seek = shown_at(59);
        frames[60].display_at = before_seek - 2.0;
        for (j, frame) in frames.iter_mut().enumerate().skip(60) {
            frame.seek_id = Some(2);
            frame.media_time += 100.0 / 24.0;
            if j > 60 {
                frame.display_at = shown_at(j - 1);
            }
        }
        // The replaced frame 59 never reaches the recording.
        let drawn: Vec<f64> = (0..119).map(|j| shown_at(j) + 9.0).collect();
        let clock = measure(&frames, &drawn, PERIOD).unwrap();
        assert!((clock.delay_ms - 9.0).abs() < 1.0 && clock.is_certain(), "{clock:?}");
        let rows = pick(&frames, &drawn, PERIOD, clock.delay_ms);
        assert_pictures(&rows, |j| match j {
            59 => None,
            j if j >= 160 => Some(j - 101),
            j => Some(j),
        });
    }

    #[test]
    fn a_clock_that_jumps_back_is_not_used() {
        let mut frames = reports(120);
        for frame in frames.iter_mut().skip(60) {
            frame.display_at -= 500.0;
        }
        let drawn: Vec<f64> = (0..120).map(|j| shown_at(j) + 9.0).collect();
        assert!(measure(&frames, &drawn, PERIOD).is_none());
    }
}
