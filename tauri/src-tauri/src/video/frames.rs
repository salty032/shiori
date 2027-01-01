use serde_json::Value;

use crate::types::{ClipFrames, ClipGap, FiniteF64};

// Calibrated to measured WGC capture latency (~21-36ms across 24/25/30fps recordings) so
// match_frames' 1-period search window covers the full WGC range without ceiling clipping.
const CAPTURE_LATENCY_MS: f64 = 22.0;
const CELL_DIFF: i16 = 5;
const CHANGED_CELLS: usize = 3;
const MISALIGN_SUSTAIN: usize = 3;
const EVERY_FRAME_SPAN: f64 = 3.0;
const EVERY_FRAME_MIN_CHANGES: usize = 5;
const EVERY_FRAME_MIN_ROWS: usize = 24;
const APPEARANCE_MIN_CHANGES: usize = 10;
const SETTLE_WINDOW: usize = 8;
const SETTLE_BIG_GAP: i64 = 3;
const LEVEL_WINDOW: usize = 5;
const MAX_SUPPLY_FPS_FOR_BITRATE: f64 = 120.0;
const BITRATE_BASE_SOURCE_FPS: f64 = 30.0;
const MAX_SOURCE_FPS_BITRATE_FACTOR: f64 = 2.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FrameVerify {
    Unknown,
    Same,
    Changed,
}

impl FrameVerify {
    fn to_code(self) -> i64 {
        match self {
            FrameVerify::Unknown => 0,
            FrameVerify::Same => 1,
            FrameVerify::Changed => 2,
        }
    }

    fn from_code(code: i64) -> Self {
        match code {
            1 => FrameVerify::Same,
            2 => FrameVerify::Changed,
            _ => FrameVerify::Unknown,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct StoredFrame {
    pub media_time: f64,
    pub frame_index: usize,
    pub captured: bool,
    pub verified: FrameVerify,
    pub misaligned: bool,
    pub after_seek: bool,
    /// A confirmed playback pause in the recording, independent of seek and picture matching.
    pub paused: bool,
    /// The recording gave no way to tell how late its pictures are, so every row may be off by whole
    /// frames. Set on all rows of a clip; kept per row so that trimming and sharing carry it along.
    pub unconfirmed: bool,
    pub presented_frames: Option<i64>,
    pub anime_gap_missing: Option<i32>,
}

pub const RECHECK_VERSION: i32 = 5;

#[derive(Debug, Clone)]
#[cfg_attr(test, derive(serde::Deserialize), serde(rename_all = "camelCase"))]
pub struct SourceFrame {
    pub media_time: f64,
    pub display_at: f64,
    pub presented_at: Option<f64>,
    pub called_at: Option<f64>,
    pub seek_id: Option<u64>,
    pub presented_frames: Option<i64>,
    pub thumb: Option<String>,
}

#[derive(Debug, Clone)]
pub struct MatchResult {
    /// Positions after collapsing duplicate reports. Media times repeat across loops.
    pub source_indices: Vec<usize>,
    pub matches: Vec<StoredFrame>,
    pub search_range_ms: (i64, i64),
    pub source_period_ms: f64,
    pub offset_ms: i64,
    pub tied_range_ms: (i64, i64),
}

#[derive(Debug, Clone, Copy, Default)]
pub struct FrameCounts {
    pub uncaptured: i32,
    pub source_frames: i32,
    pub unreported: i32,
    pub misaligned: i32,
    pub anime_missing: i32,
}

impl FrameCounts {
    // An unconfirmed table stores zero to suppress counts, not to certify a clean recording.
    pub(super) fn confirmed_misses(&self, rows: &[StoredFrame]) -> Option<i32> {
        (!rows.is_empty() && !rows.iter().any(|row| row.unconfirmed)).then_some(self.uncaptured)
    }
}

/// Preserve the seven legacy columns. Optional trailing columns record seek, uncertainty and pause.
pub fn encode_frames(frames: &[StoredFrame]) -> String {
    let rows: Vec<Value> = frames
        .iter()
        .map(|f| {
            let mut row = vec![
                Value::from(f.media_time),
                Value::from(f.frame_index as u64),
                Value::from(if f.captured { 1 } else { 0 }),
                Value::from(f.verified.to_code()),
                Value::from(if f.misaligned { 1 } else { 0 }),
                Value::from(f.presented_frames.unwrap_or(-1)),
                Value::from(f.anime_gap_missing.unwrap_or(-1)),
            ];
            if f.after_seek || f.unconfirmed || f.paused {
                row.push(Value::from(if f.after_seek { 1 } else { 0 }));
            }
            if f.unconfirmed || f.paused {
                row.push(Value::from(i32::from(f.unconfirmed)));
            }
            if f.paused {
                row.push(Value::from(1));
            }
            Value::Array(row)
        })
        .collect();
    serde_json::to_string(&rows).unwrap_or_else(|_| "[]".to_string())
}

/// Decodes a `video_frames.data` JSON string. Object forms (`{ unusable, frames }`) return `None`.
pub fn decode_frames(raw: &str) -> Option<Vec<StoredFrame>> {
    let parsed: Value = serde_json::from_str(raw).ok()?;
    decode_frames_value(&parsed)
}

fn decode_frames_value(parsed: &Value) -> Option<Vec<StoredFrame>> {
    let arr = parsed.as_array()?;
    if arr.is_empty() {
        return None;
    }

    let mut out = Vec::with_capacity(arr.len());
    for item in arr {
        let row = item.as_array()?;
        if row.len() < 3 {
            return None;
        }
        let media_time = row[0].as_f64()?;
        if !media_time.is_finite() {
            return None;
        }
        let frame_index = row[1].as_u64()? as usize;
        let captured = row[2].as_i64().unwrap_or(0) == 1;
        let verified = row
            .get(3)
            .and_then(Value::as_i64)
            .map(FrameVerify::from_code)
            .unwrap_or(FrameVerify::Unknown);
        let misaligned = row.get(4).and_then(Value::as_i64) == Some(1);
        let presented_frames = row
            .get(5)
            .and_then(Value::as_i64)
            .filter(|&v| v >= 0);
        let anime_gap_missing = row
            .get(6)
            .and_then(Value::as_i64)
            .filter(|&v| v >= 1 && v <= i64::from(i32::MAX))
            .map(|v| v as i32);

        out.push(StoredFrame {
            media_time,
            frame_index,
            captured,
            verified,
            misaligned,
            after_seek: row.get(7).and_then(Value::as_i64) == Some(1),
            paused: row.get(9).and_then(Value::as_i64) == Some(1),
            unconfirmed: row.get(8).and_then(Value::as_i64) == Some(1),
            presented_frames,
            anime_gap_missing,
        });
    }
    Some(out)
}

/// Startup needs the rows and the unusable marker from the same JSON parse.
pub(crate) fn decode_for_maintenance(raw: &str) -> Option<(Vec<StoredFrame>, bool)> {
    let parsed: Value = serde_json::from_str(raw).ok()?;
    let unusable = unusable_reason(&parsed).is_some();
    let rows = if unusable { parsed.get("frames")? } else { &parsed };
    Some((decode_frames_value(rows)?, unusable))
}

pub fn read_unusable_reason(raw: &str) -> Option<String> {
    let parsed: Value = serde_json::from_str(raw).ok()?;
    unusable_reason(&parsed).map(str::to_string)
}

fn unusable_reason(parsed: &Value) -> Option<&str> {
    let obj = parsed.as_object()?;
    obj.get("unusable")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
}

pub fn read_unusable_frames(raw: &str) -> Option<Vec<StoredFrame>> {
    let parsed: Value = serde_json::from_str(raw).ok()?;
    let obj = parsed.as_object()?;
    let frames_val = obj.get("frames")?;
    decode_frames_value(frames_val)
}

pub fn encode_unusable(reason: &str, frames: &[StoredFrame]) -> String {
    let frames_val: Value =
        serde_json::from_str(&encode_frames(frames)).unwrap_or_else(|_| Value::Array(vec![]));
    serde_json::json!({
        "unusable": reason,
        "frames": frames_val,
    })
    .to_string()
}

pub fn median_interval(times: &[f64], positive_only: bool) -> f64 {
    if times.len() < 2 {
        return 0.0;
    }
    let mut diffs: Vec<f64> = Vec::with_capacity(times.len() - 1);
    for i in 1..times.len() {
        let d = times[i] - times[i - 1];
        if positive_only && !(d > 0.0 && d.is_finite()) {
            continue;
        }
        if d.is_finite() {
            diffs.push(d);
        }
    }
    if diffs.is_empty() {
        return 0.0;
    }
    diffs.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    diffs[diffs.len() / 2]
}

/// Checks whether the recent `SETTLE_WINDOW` source-frame timestamps have settled without a
/// burst gap (`>= SETTLE_BIG_GAP` periods), matching `app/src/main/video/frame-feed.ts`.
pub fn is_steady_sequence(media_times: &[f64]) -> bool {
    if media_times.len() < SETTLE_WINDOW {
        return false;
    }
    let recent = &media_times[media_times.len() - SETTLE_WINDOW..];
    let period = median_interval(recent, false);
    if !(period > 0.0) {
        return false;
    }
    for i in 1..recent.len() {
        let diff = recent[i] - recent[i - 1];
        if (diff / period).round() as i64 >= SETTLE_BIG_GAP {
            return false;
        }
    }
    true
}

/// Computes calibrated VP8/WebM recording bitrate (bps) from measured supply FPS and source FPS,
/// matching `app/src/renderer/recorder-bitrate.ts`.
pub fn video_bitrate_for(supply_fps: f64, source_fps: Option<f64>) -> u32 {
    let base_supply = if supply_fps.is_finite() && supply_fps > 0.0 {
        supply_fps
    } else {
        60.0
    };
    let bitrate_fps = base_supply.clamp(1.0, MAX_SUPPLY_FPS_FOR_BITRATE);
    let source_factor = match source_fps {
        Some(fps) if fps.is_finite() && fps > 0.0 => {
            (fps / BITRATE_BASE_SOURCE_FPS).clamp(1.0, MAX_SOURCE_FPS_BITRATE_FACTOR)
        }
        _ => 1.0,
    };
    let bps = 12_000_000.0 * (bitrate_fps / 60.0).max(1.0).powf(0.9) * source_factor;
    bps.round().clamp(1_000_000.0, 50_000_000.0) as u32
}

/// Detects a sustained step divergence between capture `drawn_at` timestamps (ms) and encoded
/// file `pts` (s), matching `app/src/main/video/frame-verify.ts` (`findFrameDivergence`).
/// Returns `min(drawn_at.len(), pts.len())` when correspondence holds to the end.
pub fn find_frame_divergence(
    drawn_at: &[f64],
    pts: &[f64],
    tolerance_ms: Option<f64>,
) -> usize {
    let n = drawn_at.len().min(pts.len());
    if n < 2 {
        return n;
    }
    let med_gap = {
        let mut gaps: Vec<f64> = Vec::with_capacity(drawn_at.len().saturating_sub(1));
        for i in 1..drawn_at.len() {
            let g = drawn_at[i] - drawn_at[i - 1];
            if g.is_finite() && g >= 0.0 {
                gaps.push(g);
            }
        }
        if gaps.is_empty() {
            0.0
        } else {
            gaps.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
            gaps[gaps.len() / 2]
        }
    };
    let tolerance = tolerance_ms.unwrap_or_else(|| (med_gap * 0.6).max(5.0));
    let mut shift = Vec::with_capacity(n);
    for i in 0..n {
        shift.push((drawn_at[i] - drawn_at[0]) - (pts[i] - pts[0]) * 1000.0);
    }

    let median_slice = |slice: &[f64]| -> f64 {
        if slice.is_empty() {
            return 0.0;
        }
        let mut sorted = slice.to_vec();
        sorted.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
        sorted[sorted.len() / 2]
    };

    for i in 1..n {
        let before = if i < LEVEL_WINDOW {
            0.0
        } else {
            median_slice(&shift[i - LEVEL_WINDOW..i])
        };
        let after = median_slice(&shift[i..n.min(i + LEVEL_WINDOW)]);
        if (after - before).abs() <= tolerance {
            continue;
        }
        let mut j = i;
        while j < n - 1 && (shift[j] - before).abs() <= tolerance {
            j += 1;
        }
        return j;
    }
    n
}

pub(super) fn starts_segment(prev: &SourceFrame, next: &SourceFrame) -> bool {
    next.media_time < prev.media_time
        || matches!((prev.seek_id, next.seek_id), (Some(a), Some(b)) if a != b)
}

pub fn collapse_duplicate_reports(source: &[SourceFrame]) -> Vec<SourceFrame> {
    let mut frames: Vec<SourceFrame> = Vec::with_capacity(source.len());
    let mut dup_count: i64 = 0;
    for f in source {
        if let Some(prev) = frames.last() {
            if prev.media_time == f.media_time && !starts_segment(prev, f) {
                dup_count += 1;
                continue;
            }
        }
        frames.push(SourceFrame {
            media_time: f.media_time,
            display_at: f.display_at,
            presented_at: f.presented_at,
            called_at: f.called_at,
            seek_id: f.seek_id,
            presented_frames: f.presented_frames.map(|p| p - dup_count),
            thumb: f.thumb.clone(),
        });
    }
    frames
}

// A presentation counter describes what the browser presented, not every
// source tick. Use a source clock only when the entire uninterrupted clip
// fits one grid and single-tick intervals recur in both halves.
fn numbering_period(times: &[f64], rows: &[StoredFrame]) -> Option<f64> {
    if rows.iter().skip(1).any(|r| r.after_seek) || rows.iter().any(|r| r.paused || r.unconfirmed) {
        return None;
    }
    let tick = table_period_ms(times, rows)? / 1000.0;
    if tick < 1.0 / 240.0 || !fits_timestamps(&[times], tick, tick) {
        return None;
    }
    let mid = (times.len() - 1) / 2;
    let mut singles = [0, 0];
    for (i, pair) in times.windows(2).enumerate() {
        let step = ((pair[1] - pair[0]) / tick).round();
        if step < 1.0 {
            return None;
        }
        // Every other report may be missing throughout a clip. Such a
        // counter jump is not evidence for a slower source clock.
        let consecutive = rows[i].presented_frames.zip(rows[i + 1].presented_frames)
            .is_none_or(|(a, b)| a.checked_add(1) == Some(b));
        if step == 1.0 && consecutive {
            singles[usize::from(i >= mid)] += 1;
        }
    }
    (singles[0] >= 3 && singles[1] >= 3).then_some(tick)
}

// Older tables could split three source ticks into two equal intervals
// when a browser report was missing. The midpoint is ambiguous. Count it
// at the earlier tick for numbering only, keeping both anchors untouched.
// Keep the original times unless the whole adjusted series passes the
// same clock checks as a regular table.
fn numbering_clock(times: &mut [f64], rows: &[StoredFrame]) -> Option<f64> {
    if let Some(tick) = numbering_period(times, rows) {
        return Some(tick);
    }
    if times.len() < 20 || rows.iter().any(|r| r.paused || r.unconfirmed)
        || rows.iter().skip(1).any(|r| r.after_seek)
    {
        return None;
    }
    let shortest = times.windows(2).map(|p| p[1] - p[0]).fold(f64::INFINITY, f64::min);
    if shortest <= 0.0 {
        return None;
    }
    let mut adjusted = None;
    for i in 1..times.len() - 1 {
        let (a, b) = (times[i - 1], times[i + 1]);
        let row = &rows[i];
        if !row.captured || row.verified != FrameVerify::Unknown || row.misaligned
            || (times[i] - (a + b) / 2.0).abs() > 1e-9
            || ((b - a) / shortest).round() != 3.0
        {
            continue;
        }
        let n = row.presented_frames;
        if n.is_none() || rows[i - 1].presented_frames.and_then(|x| x.checked_add(1)) != n
            || n.and_then(|x| x.checked_add(1)) != rows[i + 1].presented_frames
        {
            continue;
        }
        adjusted.get_or_insert_with(|| times.to_vec())[i] = a + (b - a) / 3.0;
    }
    let adjusted = adjusted?;
    let tick = numbering_period(&adjusted, rows)?;
    times.copy_from_slice(&adjusted);
    Some(tick)
}

pub fn find_clip_gaps(frames: &[StoredFrame]) -> Vec<ClipGap> {
    if frames.len() < 3 {
        return Vec::new();
    }
    let mut times: Vec<f64> = frames.iter().map(|f| f.media_time).collect();
    let median = median_interval(&times, false);
    if !(median > 0.0) {
        return Vec::new();
    }

    let grid = numbering_clock(&mut times, frames);
    let mut gaps = Vec::new();
    for i in 0..(frames.len() - 1) {
        if frames[i + 1].after_seek || frames[i + 1].media_time < frames[i].media_time {
            continue;
        }
        let diff = times[i + 1] - times[i];
        let estimated = (diff / grid.unwrap_or(median)).round() as i64 - 1;
        let counted = match (frames[i].presented_frames, frames[i + 1].presented_frames) {
            (Some(from), Some(to)) if to > from => Some(to - from - 1),
            _ => None,
        };
        let missing = match counted {
            Some(c) => c.max(estimated),
            None => estimated,
        };
        if missing >= 1 {
            let measured = counted.map(|c| c == estimated).unwrap_or(false);
            let missing_i32 = missing.min(i64::from(i32::MAX)) as i32;
            let anime_missing = if grid.is_some() {
                // Keep the notification count for diagnostics only. A skipped
                // notification may also span two consecutive source ticks.
                Some(estimated.min(i64::from(i32::MAX)) as i32)
            } else if measured {
                Some(missing_i32)
            } else {
                frames[i].anime_gap_missing
            };
            gaps.push(ClipGap {
                after_index: i as u32,
                missing: missing_i32,
                measured,
                anime_missing,
            });
        }
    }
    gaps
}

pub(crate) fn confirmed_start(frames: &[StoredFrame]) -> Option<f64> {
    // Leading missed rows borrow frame zero for display. Only its actual owner
    // identifies the first picture, and a later file frame cannot stand in for it.
    let mut owners = frames.iter().take_while(|f| f.frame_index == 0).filter(|f| f.captured);
    let first = owners.next()?;
    (owners.next().is_none() && !first.misaligned && !first.unconfirmed
        && first.media_time.is_finite() && first.media_time >= 0.0)
        .then_some(first.media_time)
}

#[test]
fn confirmed_start_skips_only_placeholders_for_the_same_recorded_picture() {
    let mut rows = decode_frames("[[2.544,0,0,2,0,62,-1],[2.586,0,1,0,0,63,-1]]").unwrap();
    assert_eq!(confirmed_start(&rows), Some(2.586));
    rows[1].frame_index = 1;
    assert_eq!(confirmed_start(&rows), None);
    rows[1].frame_index = 0;
    rows[0].captured = true;
    assert_eq!(confirmed_start(&rows), None);
}

pub fn count_frame_table(frames: &[StoredFrame]) -> FrameCounts {
    // Which frames are missing or reused is unknown as long as the pairing itself is. The viewer
    // says so instead, and the detail panel must not show numbers the viewer does not.
    if frames.iter().any(|f| f.unconfirmed) {
        return FrameCounts {
            uncaptured: 0,
            source_frames: frames.len() as i32,
            unreported: 0,
            misaligned: 0,
            anime_missing: 0,
        };
    }
    let gaps = find_clip_gaps(frames);
    let unreported: i32 = gaps.iter().map(|g| g.missing).sum();
    // Electron shared/frame-severity.ts (`missingFrameCount`): unestimated technical gaps count as
    // 0 for `anime_missing` — never fall back to `g.missing` (which includes +1 hold boundaries).
    let anime_missing: i32 = gaps.iter().map(|g| g.anime_missing.unwrap_or(0)).sum();
    FrameCounts {
        uncaptured: frames.iter().filter(|f| !f.captured).count() as i32,
        source_frames: frames.len() as i32,
        unreported,
        misaligned: frames.iter().filter(|f| f.misaligned).count() as i32,
        anime_missing,
    }
}

pub fn signatures_differ(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return true;
    }
    let mut moved = 0usize;
    for (&x, &y) in a.iter().zip(b.iter()) {
        if (i16::from(x) - i16::from(y)).abs() >= CELL_DIFF {
            moved += 1;
            if moved >= CHANGED_CELLS {
                return true;
            }
        }
    }
    false
}

pub fn apply_anime_gap_estimates(
    input: &[StoredFrame],
    signatures: &[Vec<u8>],
    file_pts: &[f64],
) -> (Vec<StoredFrame>, bool) {
    let mut frames: Vec<StoredFrame> = input
        .iter()
        .cloned()
        .map(|mut f| {
            f.anime_gap_missing = None;
            f
        })
        .collect();

    let times: Vec<f64> = frames.iter().map(|f| f.media_time).collect();
    let period = median_interval(&times, true);

    if period > 0.0 && file_pts.len() == signatures.len() {
        let raw_gaps = find_clip_gaps(&frames);
        for gap in raw_gaps {
            let idx = gap.after_index as usize;
            if idx + 1 >= frames.len() {
                continue;
            }
            if frames[idx].misaligned || frames[idx + 1].misaligned {
                continue;
            }
            let left_f = frames[idx].frame_index;
            let right_f = frames[idx + 1].frame_index;
            if right_f <= left_f || right_f >= file_pts.len() {
                continue;
            }
            let mut changes = Vec::new();
            for i in (left_f + 1)..=right_f {
                if signatures_differ(&signatures[i - 1], &signatures[i]) {
                    changes.push(i);
                }
            }
            if changes.len() < 2 {
                continue;
            }
            let dur = file_pts[*changes.last().unwrap()] - file_pts[changes[0]];
            if !(dur > 0.0) {
                continue;
            }
            let missing = (dur / period).round() as i32;
            if missing >= 1 && missing <= gap.missing {
                frames[idx].anime_gap_missing = Some(missing);
            }
        }
    }

    let changed = frames
        .iter()
        .zip(input.iter())
        .any(|(a, b)| a.anime_gap_missing != b.anime_gap_missing);
    (frames, changed)
}

pub fn verify_frame_table(table: &[StoredFrame], signatures: &[Vec<u8>]) -> (Vec<StoredFrame>, i32) {
    let mut frames = table.to_vec();
    let mut changed = 0i32;
    let mut unknown = 0i32;

    for k in 0..frames.len() {
        if frames[k].captured {
            frames[k].verified = FrameVerify::Unknown;
            continue;
        }
        let a = frames[k].frame_index;
        let verdict = if a >= signatures.len() {
            FrameVerify::Unknown
        } else {
            let mut next_idx: Option<usize> = None;
            for f in &frames[(k + 1)..] {
                if f.frame_index != a {
                    next_idx = Some(f.frame_index);
                    break;
                }
            }
            match next_idx {
                Some(b) if b > a && b < signatures.len() => {
                    let any_diff = ((a + 1)..=b)
                        .any(|j| signatures_differ(&signatures[j - 1], &signatures[j]));
                    if any_diff {
                        FrameVerify::Changed
                    } else {
                        FrameVerify::Same
                    }
                }
                _ => FrameVerify::Unknown,
            }
        };
        frames[k].verified = verdict;
        match verdict {
            FrameVerify::Changed => changed += 1,
            FrameVerify::Unknown => unknown += 1,
            FrameVerify::Same => {}
        }
    }

    (frames, changed + unknown)
}

pub fn check_table_against_file(frames: &[StoredFrame], pts: &[f64]) -> Vec<StoredFrame> {
    let trimmed: Vec<StoredFrame> = frames
        .iter()
        .filter(|f| f.frame_index < pts.len())
        .cloned()
        .collect();
    if trimmed.len() < 3 {
        return Vec::new();
    }
    let times: Vec<f64> = trimmed.iter().map(|f| f.media_time).collect();
    let period = median_interval(&times, false);
    if !(period > 0.0) {
        return Vec::new();
    }

    let mut base = &trimmed[0];
    let limit = period * 1000.0;
    let over: Vec<bool> = trimmed
        .iter()
        .enumerate()
        .map(|(i, f)| {
            if i > 0 && (f.after_seek || f.media_time < trimmed[i - 1].media_time) {
                base = f;
            }
            let diff_ms =
                ((f.media_time - base.media_time) - (pts[f.frame_index] - pts[base.frame_index]))
                    * 1000.0;
            diff_ms.abs() >= limit
        })
        .collect();

    trimmed
        .into_iter()
        .enumerate()
        .map(|(i, mut f)| {
            if !over[i] {
                f.misaligned = false;
                return f;
            }
            let mut run = 0usize;
            let mut j = i;
            while j < over.len() && over[j] {
                run += 1;
                j += 1;
            }
            let mut k = i;
            while k > 0 && over[k - 1] {
                run += 1;
                k -= 1;
            }
            f.misaligned = run >= MISALIGN_SUSTAIN;
            f
        })
        .collect()
}

// The source rate describes the media timeline. The search window for captured
// pictures was calibrated on the cadence of reports, which can be much slower.
#[derive(Clone, Copy, PartialEq)]
enum PeriodUse {
    Metadata,
    Matching,
}

pub fn fit_source_period_ms(frames: &[SourceFrame]) -> Option<f64> {
    report_period_ms(frames, PeriodUse::Metadata)
}

pub(super) fn table_period_ms(times: &[f64], rows: &[StoredFrame]) -> Option<f64> {
    fit_grid_period_ms(times, |i| rows[i].after_seek, PeriodUse::Metadata)
}

fn report_period_ms(frames: &[SourceFrame], usage: PeriodUse) -> Option<f64> {
    let times: Vec<_> = frames.iter().map(|f| f.media_time).collect();
    fit_grid_period_ms(&times, |i| starts_segment(&frames[i - 1], &frames[i]), usage)
}

/// Fit one slope with a separate time origin per playback segment. A seek must
/// never contribute a time interval, even if the first frame report was lost.
fn fit_grid_period_ms(
    media_times: &[f64],
    boundary: impl Fn(usize) -> bool,
    usage: PeriodUse,
) -> Option<f64> {
    if media_times.len() < 20 {
        return None;
    }
    let mut steps = Vec::new();
    let mut segments = Vec::new();
    let mut start = 0;
    for i in 1..media_times.len() {
        let step = media_times[i] - media_times[i - 1];
        if step > 0.0 && !boundary(i) {
            steps.push(step);
        } else {
            segments.push(&media_times[start..i]);
            start = i;
        }
    }
    segments.push(&media_times[start..]);
    // Do not infer fps from a handful of isolated frames between seeks.
    if steps.len() < 19 {
        return None;
    }
    let ordered = (usage == PeriodUse::Metadata).then(|| steps.clone());
    let mid = steps.len() / 2;
    let median = *steps.select_nth_unstable_by(mid, f64::total_cmp).1;
    let current = fit_segments(&segments, median)?;
    if let Some(ordered) = ordered {
        let shortest = ordered.iter().copied().fold(f64::INFINITY, f64::min);
        // A missing report can make two or more ticks the median. Only try a
        // finer grid when it actually changes the inferred number of ticks.
        if shortest >= 1.0 / 240.0 && median >= 1.5 * shortest
            && !fits_timestamps(&segments, median, current)
        {
            if let Some(candidate) = fit_segments(&segments, shortest) {
                // Isolated half-tick anomalies or a short burst at one end
                // must not double the saved fps. Require recurring single
                // ticks in both halves, allowing for millisecond rounding.
                let supported = |part: &[f64]| {
                    let singles = part.iter().filter(|&&d| (d - candidate).abs() <= 0.001 + 1e-9).count();
                    singles >= 3 && singles * 5 >= part.len()
                };
                if supported(&ordered[..mid]) && supported(&ordered[mid..])
                    && fits_timestamps(&segments, shortest, candidate)
                {
                    return Some(candidate * 1000.0);
                }
            }
        }
    }
    Some(current * 1000.0)
}

// Each segment may have its own origin. Bound the full range of timing errors,
// allowing 1 ms of timestamp quantization and 0.5 ms for the fitted slope.
fn fits_timestamps(segments: &[&[f64]], seed: f64, period: f64) -> bool {
    segments.iter().all(|segment| {
        let (mut ticks, mut low, mut high) = (0.0, 0.0_f64, 0.0_f64);
        for pair in segment.windows(2) {
            ticks += ((pair[1] - pair[0]) / seed).round().max(1.0);
            let error = pair[1] - segment[0] - ticks * period;
            low = low.min(error);
            high = high.max(error);
        }
        high - low <= 0.0015
    })
}

fn fit_segments(segments: &[&[f64]], seed: f64) -> Option<f64> {
    let mut numerator = 0.0;
    let mut denominator = 0.0;
    for segment in segments {
        let (xy, xx) = grid_sums(segment, seed);
        numerator += xy;
        denominator += xx;
    }
    let period = numerator / denominator;
    (period.is_finite() && period > 0.0).then_some(period)
}

// Within-segment covariance and variance sums, weighted by the spread of frame indices.
fn grid_sums(media_times: &[f64], median: f64) -> (f64, f64) {
    let mut n: Vec<f64> = Vec::with_capacity(media_times.len());
    n.push(0.0);
    for i in 1..media_times.len() {
        let step = ((media_times[i] - media_times[i - 1]) / median)
            .round()
            .max(1.0);
        n.push(*n.last().unwrap() + step);
    }
    let count = media_times.len() as f64;
    let (mut sn, mut st, mut snn, mut snt) = (0.0, 0.0, 0.0, 0.0);
    for i in 0..media_times.len() {
        sn += n[i];
        let elapsed = media_times[i] - media_times[0];
        st += elapsed;
        snn += n[i] * n[i];
        snt += n[i] * elapsed;
    }
    ((count * snt - sn * st) / count, (count * snn - sn * sn) / count)
}

/// Matches browser `SourceFrame` reports against recorded frame timestamps `drawn_at` (epoch ms),
/// optionally refined by `picture_changed` booleans. Port of `app/src/main/video/frame-match.ts`.
pub fn match_frames(
    source: &[SourceFrame],
    drawn_at: &[f64],
    picture_changed: Option<&[bool]>,
) -> Option<Vec<StoredFrame>> {
    match_frames_detailed(source, drawn_at, picture_changed).map(|r| r.matches)
}

/// Full port of `matchFrames` in `app/src/main/video/frame-match.ts` returning both matched rows
/// and the search-window metadata required by `align_whole_recording`.
pub fn match_frames_detailed(
    source: &[SourceFrame],
    drawn_at: &[f64],
    picture_changed: Option<&[bool]>,
) -> Option<MatchResult> {
    if source.is_empty() || drawn_at.is_empty() {
        return None;
    }
    let frames = collapse_duplicate_reports(source);
    let period_ms = report_period_ms(&frames, PeriodUse::Matching).unwrap_or(1000.0 / 24.0);

    let usable_pic = picture_changed.filter(|pc| pc.len() == drawn_at.len());
    let appeared = usable_pic.and_then(|pc| appearance_latency(&frames, drawn_at, pc, period_ms));

    // Match JS Math.round (half toward +inf) for negative values
    let window_lo = ((CAPTURE_LATENCY_MS - period_ms / 2.0) + 0.5).floor() as i64;
    let search_hi = window_lo + (period_ms.round() as i64).max(1) - 1;
    let search_lo = match appeared {
        Some(a) => a.max(window_lo).min(search_hi),
        None => window_lo,
    };

    let runs = usable_pic.and_then(|pc| {
        let dense = every_frame_rows(&frames, drawn_at, pc, period_ms)?;
        let mut run = Vec::with_capacity(pc.len());
        let mut first = Vec::new();
        let mut r: isize = -1;
        for (k, &ch) in pc.iter().enumerate() {
            if k == 0 || ch {
                r += 1;
                first.push(k);
            }
            run.push(r as usize);
        }
        Some((run, first, dense))
    });

    let bounds = usable_pic
        .map(|pc| change_bounds(&frames, drawn_at, pc, search_lo as f64, search_hi as f64))
        .unwrap_or_default();

    let pick_indices = |offset_ms: f64| -> Vec<usize> {
        let mut idx = Vec::with_capacity(frames.len());
        let mut i = 0usize;
        for f in &frames {
            let target = f.display_at + offset_ms;
            while i + 1 < drawn_at.len() && drawn_at[i] < target {
                i += 1;
            }
            idx.push(i);
        }
        idx
    };

    let last_drawn = *drawn_at.last().unwrap();
    let pick = |offset_ms: f64, repair: bool| -> Vec<StoredFrame> {
        let mut idx = pick_indices(offset_ms);
        if repair {
            if let Some((ref run, ref first, ref dense)) = runs {
                for k in 1..idx.len().saturating_sub(1) {
                    if !dense[k - 1] || !dense[k] || !dense[k + 1] {
                        continue;
                    }
                    let rk = run[idx[k]];
                    let rprev = run[idx[k - 1]];
                    let rnext = run[idx[k + 1]];
                    if rk == rprev && rnext >= rk + 2 {
                        idx[k] = first[rk + 1];
                    } else if rk >= rprev + 2 && rnext == rk {
                        idx[k] = first[rk - 1];
                    }
                }
            }
        }
        let mut out: Vec<StoredFrame> = idx
            .iter()
            .enumerate()
            .map(|(k, &fi)| {
                let next_after =
                    k + 1 < frames.len() && frames[k + 1].display_at + offset_ms > last_drawn;
                let captured = if next_after {
                    frames[k].display_at + offset_ms <= last_drawn
                } else if k + 1 < idx.len() {
                    idx[k + 1] != fi
                } else {
                    drawn_at[fi] >= frames[k].display_at + offset_ms
                };
                StoredFrame {
                    media_time: frames[k].media_time,
                    frame_index: fi,
                    captured,
                    verified: FrameVerify::Unknown,
                    misaligned: false,
                    after_seek: k > 0 && starts_segment(&frames[k - 1], &frames[k]),
                    paused: false,
                    unconfirmed: false,
                    presented_frames: frames[k].presented_frames,
                    anime_gap_missing: None,
                }
            })
            .collect();
        for k in 1..out.len() {
            if !out[k].captured {
                out[k].frame_index = out[k - 1].frame_index;
            }
        }
        out
    };

    let scale = frames.len().max(bounds.len()) as i64 + 1;
    let mut best_score = i64::MIN;
    let mut tied: Vec<i64> = Vec::new();

    for offset in search_lo..=search_hi {
        let off_f = offset as f64;
        let mut distinct = 0i64;
        if let Some((ref run, _, ref dense)) = runs {
            let idx = pick_indices(off_f);
            for k in 1..idx.len() {
                if dense[k] && dense[k - 1] && run[idx[k]] != run[idx[k - 1]] {
                    distinct += 1;
                }
            }
        }
        let satisfied = bounds
            .iter()
            .filter(|&&(above, at_most)| off_f > above && off_f <= at_most)
            .count() as i64;
        let cap_cnt = pick(off_f, false).iter().filter(|m| m.captured).count() as i64;
        let score = (distinct * scale + satisfied) * scale + cap_cnt;
        if score > best_score {
            best_score = score;
            tied.clear();
            tied.push(offset);
        } else if score == best_score {
            tied.push(offset);
        }
    }

    if tied.is_empty() {
        return None;
    }
    let best_offset_int = tied[tied.len() / 2];
    let best_offset = best_offset_int as f64;
    let tied_range_ms = (tied[0], *tied.last().unwrap_or(&tied[0]));
    let picked = pick(best_offset, true);

    let first_drawn = drawn_at[0];
    let mut matches: Vec<StoredFrame> = Vec::new();
    let mut source_indices = Vec::new();
    for (k, item) in picked.into_iter().enumerate() {
        let start = frames[k].display_at + best_offset;
        let end = if k + 1 < frames.len() {
            frames[k + 1].display_at + best_offset
        } else {
            start + period_ms
        };
        if end <= first_drawn || start > last_drawn {
            continue;
        }
        source_indices.push(k);
        matches.push(item);
    }

    if let Some(pc) = usable_pic {
        while matches.len() > 1 && matches[0].frame_index == 0 {
            let next_fi = matches[1].frame_index;
            let changed_between = (1..=next_fi).any(|s| pc[s]);
            if changed_between {
                break;
            }
            matches.remove(0);
            source_indices.remove(0);
        }
    }

    if matches.is_empty() {
        None
    } else {
        Some(MatchResult {
            source_indices,
            matches,
            search_range_ms: (search_lo, search_hi),
            source_period_ms: period_ms,
            offset_ms: best_offset_int,
            tied_range_ms,
        })
    }
}

fn every_frame_rows(
    frames: &[SourceFrame],
    drawn_at: &[f64],
    changed: &[bool],
    period_ms: f64,
) -> Option<Vec<bool>> {
    let span = EVERY_FRAME_SPAN * period_ms;
    let mut dense = Vec::with_capacity(frames.len());
    let (mut lo, mut hi, mut count) = (0usize, 0usize, 0usize);
    for f in frames {
        let center = f.display_at + CAPTURE_LATENCY_MS;
        while hi < drawn_at.len() && drawn_at[hi] < center + span {
            if changed[hi] {
                count += 1;
            }
            hi += 1;
        }
        while lo < hi && drawn_at[lo] < center - span {
            if changed[lo] {
                count -= 1;
            }
            lo += 1;
        }
        dense.push(count >= EVERY_FRAME_MIN_CHANGES);
    }
    if dense.iter().filter(|&&v| v).count() >= EVERY_FRAME_MIN_ROWS {
        Some(dense)
    } else {
        None
    }
}

fn change_bounds(
    frames: &[SourceFrame],
    drawn_at: &[f64],
    changed: &[bool],
    search_lo: f64,
    search_hi: f64,
) -> Vec<(f64, f64)> {
    let mut out = Vec::new();
    let mut k = 0usize;
    for s in 1..drawn_at.len() {
        if !changed[s] {
            continue;
        }
        let mid = (drawn_at[s] + drawn_at[s - 1]) / 2.0;
        while k + 1 < frames.len() && mid - frames[k + 1].display_at > search_lo {
            k += 1;
        }
        let lat = mid - frames[k].display_at;
        if k == 0 || lat <= search_lo || lat > search_hi + 1.0 {
            continue;
        }
        out.push((
            drawn_at[s - 1] - frames[k].display_at,
            drawn_at[s - 1] - frames[k - 1].display_at,
        ));
    }
    out
}

fn appearance_latency(
    frames: &[SourceFrame],
    drawn_at: &[f64],
    changed: &[bool],
    period_ms: f64,
) -> Option<i64> {
    if period_ms <= 2.0 * CAPTURE_LATENCY_MS {
        return None;
    }
    let mut lat = Vec::new();
    let mut k = 0usize;
    for s in 1..drawn_at.len() {
        if !changed[s] {
            continue;
        }
        let mid = (drawn_at[s] + drawn_at[s - 1]) / 2.0;
        while k + 1 < frames.len() && frames[k + 1].display_at <= mid {
            k += 1;
        }
        if frames[k].display_at <= mid {
            lat.push(mid - frames[k].display_at);
        }
    }
    if lat.len() < APPEARANCE_MIN_CHANGES {
        return None;
    }
    lat.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    Some(lat[lat.len() / 2].round() as i64)
}

fn file_frame_dur(pts: &[f64], i: usize) -> f64 {
    if i + 1 < pts.len() {
        pts[i + 1] - pts[i]
    } else if i > 0 {
        pts[i] - pts[i - 1]
    } else {
        0.0
    }
}

/// Builds renderer `ClipFrames` including `dur`, `quality`, and exact `gaps` (`ClipGap`),
/// matching `app/src/main/ipc/ipc-video.ts` (`buildClipFrames`).
pub fn build_clip_frames(pts: &[f64], table: Option<&[StoredFrame]>) -> ClipFrames {
    let usable: Vec<StoredFrame> = table
        .map(|t| {
            t.iter()
                .filter(|f| f.frame_index < pts.len())
                .cloned()
                .collect()
        })
        .unwrap_or_default();

    if usable.is_empty() {
        return ClipFrames {
            interrupted: false,
            file_pts_range: None,
            row_key: None,
            pts: pts.iter().copied().map(FiniteF64::from).collect(),
            dur: (0..pts.len())
                .map(|i| FiniteF64::from(file_frame_dur(pts, i)))
                .collect(),
            source_based: false,
            quality: Vec::new(),
            gaps: Vec::new(),
            unconfirmed: false,
        };
    }

    let out_pts: Vec<FiniteF64> = usable
        .iter()
        .map(|f| FiniteF64::from(pts[f.frame_index]))
        .collect();
    let out_dur: Vec<FiniteF64> = usable
        .iter()
        .map(|f| FiniteF64::from(file_frame_dur(pts, f.frame_index)))
        .collect();
    let quality: Vec<u8> = usable
        .iter()
        .map(|f| {
            if f.misaligned {
                4
            } else if f.captured {
                0
            } else {
                1
            }
        })
        .collect();
    let gaps = find_clip_gaps(&usable);

    ClipFrames {
        interrupted: usable.iter().any(|f| f.paused)
            || usable.windows(2).any(|w| w[1].after_seek || w[1].media_time < w[0].media_time),
        // The first and last recorded pictures can lie outside the source
        // table (a pause at either end). Never add synthetic source rows.
        file_pts_range: Some([FiniteF64::from(pts[0]), FiniteF64::from(pts[pts.len() - 1])]),
        row_key: None,
        pts: out_pts,
        dur: out_dur,
        source_based: true,
        quality,
        gaps,
        unconfirmed: usable.iter().any(|f| f.unconfirmed),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sparse_table(rate: f64) -> Vec<StoredFrame> {
        // A duplicate notification, a skipped presentation and a missing
        // browser report need not have the same counter and media-time deltas.
        let mut frames = Vec::new();
        let mut tick = 0;
        let template = decode_frames("[[0,0,1,0,0,1,-1]]").unwrap().remove(0);
        for i in 0..90 {
            let mut row = template.clone();
            row.media_time = (tick as f64 * 1000.0 / rate).round() / 1000.0;
            row.frame_index = tick;
            row.presented_frames = Some(1 + i as i64 + i as i64 / 2);
            frames.push(row);
            tick += [1, 2, 2, 1, 3][i % 5];
        }
        frames
    }

    #[test]
    fn sparse_numbers_follow_source_time_even_when_reports_look_like_half_rate() {
        for rate in [24000.0/1001.0, 24.0, 25.0, 30000.0/1001.0, 30.0, 60000.0/1001.0, 60.0] {
            let mut rows = sparse_table(rate);
            rows[1].anime_gap_missing = Some(2);
            let gaps = find_clip_gaps(&rows);
            let mut number = 1;
            for (i, row) in rows.iter().enumerate() {
                assert_eq!(number, row.frame_index + 1, "rate {rate} row {i}");
                number += 1 + gaps.iter().find(|g| g.after_index == i as u32)
                    .map_or(0, |g| g.anime_missing.unwrap() as usize);
            }
            assert_eq!(count_frame_table(&rows).anime_missing as usize, number - 1 - rows.len());
        }
    }

    #[test]
    fn legacy_half_tick_does_not_compress_the_rest_of_the_clip() {
        let mut rows = sparse_table(60.0);
        // One old interpolated row split three ticks into two 25 ms intervals.
        let i = 31;
        let mut t = 0;
        for (j, row) in rows.iter_mut().enumerate() {
            row.media_time = (t as f64 * 1000.0 / 60.0).round() / 1000.0;
            row.frame_index = t;
            row.presented_frames = Some(j as i64);
            t += [1, 2, 2, 1, 3][j % 5];
        }
        rows[i].media_time = (rows[i-1].media_time + rows[i+1].media_time) / 2.0;
        let original = rows.clone();
        let gaps = find_clip_gaps(&rows);
        let mut number = 0;
        for (j, row) in rows.iter().enumerate() {
            assert_eq!(number, row.frame_index, "row {j}");
            number += 1 + gaps.iter().find(|g| g.after_index as usize == j)
                .map_or(0, |g| g.anime_missing.unwrap() as usize);
        }
        assert_eq!(rows, original);
        rows[i].media_time += 0.003;
        assert!(find_clip_gaps(&rows).iter().any(|g| g.anime_missing.is_none()));
    }

    #[test]
    fn a_counter_jumping_on_every_report_cannot_establish_a_slower_clock() {
        let mut rows = sparse_table(60.0);
        for (i, row) in rows.iter_mut().enumerate() {
            row.media_time = i as f64 / 30.0;
            row.presented_frames = Some(2 * i as i64);
        }
        let gaps = find_clip_gaps(&rows);
        assert_eq!(gaps.len(), rows.len() - 1);
        assert!(gaps.iter().all(|g| g.anime_missing.is_none()));
    }

    #[test]
    fn an_interruption_or_irregular_clock_does_not_authorize_grid_numbers() {
        for mode in 0..4 {
            let mut rows = sparse_table(60.0);
            match mode {
                0 => rows[44].after_seek = true,
                1 => rows[44].paused = true,
                2 => rows[44].media_time += 0.005,
                _ => rows.truncate(12),
            }
            assert!(find_clip_gaps(&rows).iter().any(|g| g.anime_missing.is_none()));
        }
    }

    #[test]
    fn recorded_edges_survive_when_the_source_table_only_covers_playback() {
        let pts = [0., 6.415, 6.457, 10.];
        let table = decode_frames("[[1,1,1,0,0,1,-1],[1.042,2,1,0,0,2,-1]]").unwrap();
        let clip = build_clip_frames(&pts, Some(&table));
        assert_eq!(clip.pts.len(), 2);
        assert_eq!(clip.file_pts_range.unwrap().map(|v| v.0), [0., 10.]);
    }

    #[test]
    fn sparse_reports_keep_the_source_rate_separate_from_the_matching_window() {
        for rate in [24000.0 / 1001.0, 24.0, 25.0, 30000.0 / 1001.0, 30.0, 50.0, 60000.0 / 1001.0, 60.0] {
            let mut frame = 0;
            let src: Vec<_> = (0..300).map(|i| {
                frame += [2, 1, 2, 3, 1, 2][i % 6];
                let seek = i >= 150;
                let t = frame as f64 / rate + if seek { 11.234 } else { 0.0 };
                SourceFrame {
                    media_time: (t * 1000.0).round() / 1000.0,
                    display_at: frame as f64 * 1000.0 / rate,
                    presented_at: None, called_at: None,
                    seek_id: Some(seek as u64),
                    presented_frames: Some(i as i64 + 1), thumb: None,
                }
            }).collect();
            let fps = 1000.0 / fit_source_period_ms(&src).unwrap();
            assert!((fps / rate - 1.0).abs() < 0.001, "{rate} estimated as {fps}");
            let times: Vec<_> = src.iter().map(|f| f.media_time).collect();
            let legacy = fit_grid_period_ms(&times, |i| i == 150, PeriodUse::Matching).unwrap();
            let drawn: Vec<_> = src.iter().map(|f| f.display_at + 20.0).collect();
            let result = match_frames_detailed(&src, &drawn, None).unwrap();
            assert_eq!(result.source_period_ms, legacy);
        }
    }

    #[test]
    fn isolated_half_steps_or_a_short_burst_do_not_double_the_rate() {
        for burst in [false, true] {
            let src: Vec<_> = (0..600).map(|i| {
                let tick = if burst { 2 * i - i.min(50) } else {
                    2 * i + i32::from(i == 45 || i == 360)
                };
                SourceFrame {
                    media_time: (tick as f64 * 1000.0 / 60.0).round() / 1000.0,
                    display_at: i as f64 * 1000.0 / 30.0,
                    presented_at: None, called_at: None, seek_id: None,
                    presented_frames: Some(i as i64), thumb: None,
                }
            }).collect();
            let times: Vec<_> = src.iter().map(|f| f.media_time).collect();
            assert_eq!(fit_source_period_ms(&src), fit_grid_period_ms(&times, |_| false, PeriodUse::Matching));
        }
    }

    #[test]
    fn rewind_does_not_change_source_period() {
        for rate in [24.0, 30.0, 60.0] {
            // Replay 746 crossed the end of a 240-frame test video at report 29.
            for rewind in [rate, rate * 2.0, 240.0] {
                let times: Vec<_> = (0..203).map(|i| {
                    let pos = 211.0 + i as f64 - if i >= 29 { rewind } else { 0.0 };
                    (pos * 1001.0 / rate * 1000.0).round() / 1e6
                }).collect();
                let period = fit_grid_period_ms(&times, |_| false, PeriodUse::Metadata).unwrap();
                assert!((period - 1001.0 / rate).abs() < 0.0001, "{rate}: {period}");
            }
        }
    }

    #[test]
    fn seek_is_not_a_gap_but_real_missing_reports_survive_roundtrip() {
        let dt = 1001.0 / 24.0;
        let make = |k: usize| SourceFrame {
            media_time: k as f64 * dt / 1000.0 + if k >= 30 { 5.0 } else { 0.0 },
            display_at: 1000.0 + k as f64 * dt,
            presented_at: None,
            called_at: None,
            seek_id: Some(if k >= 30 { 1 } else { 0 }),
            presented_frames: Some(k as i64 + 1),
            thumb: None,
        };
        let mut source: Vec<_> = (0..90).filter(|k| !(50..53).contains(k)).map(make).collect();
        let drawn: Vec<_> = (0..90).map(|k| make(k).display_at + 22.0).collect();
        let pts: Vec<_> = (0..90).map(|k| k as f64 * dt / 1000.0).collect();
        let matched = match_frames_detailed(&source, &drawn, None).unwrap();
        assert!((matched.source_period_ms - dt).abs() < 1e-6);
        let saved = decode_frames(&encode_frames(&matched.matches)).unwrap();
        assert_eq!(saved.len(), 87);
        assert!(saved[30].after_seek);
        assert_eq!(saved[30].frame_index, 30);
        let gaps = find_clip_gaps(&saved);
        assert_eq!(gaps.len(), 1);
        assert_eq!((gaps[0].after_index, gaps[0].missing, gaps[0].measured), (49, 3, true));
        let checked = check_table_against_file(&saved, &pts);
        assert_eq!(checked.len(), saved.len());
        assert!(checked.iter().all(|f| !f.misaligned));
        let mut shifted = saved.clone();
        for f in &mut shifted[60..] {
            f.frame_index -= 2;
        }
        assert!(check_table_against_file(&shifted, &pts)[65].misaligned);

        // Without an explicit seek, even a long gap may be genuine.
        for f in &mut source {
            f.seek_id = None;
        }
        let legacy = match_frames(&source, &drawn, None).unwrap();
        assert_eq!(find_clip_gaps(&legacy).len(), 2);
    }

    #[test]
    fn an_unconfirmed_pairing_is_kept_through_saving_and_trimming_and_hides_the_counts() {
        let row = |k: usize, unconfirmed: bool| StoredFrame {
            media_time: k as f64 / 32.0,
            frame_index: k,
            captured: k != 2,
            verified: FrameVerify::Unknown,
            misaligned: k == 3,
            after_seek: k == 4,
            paused: false,
            unconfirmed,
            presented_frames: Some(k as i64),
            anime_gap_missing: None,
        };
        let pts: Vec<f64> = (0..6).map(|k| k as f64 / 32.0).collect();
        let marked: Vec<_> = (0..6).map(|k| row(k, true)).collect();
        assert_eq!(decode_frames(&encode_frames(&marked)).unwrap(), marked);
        let trimmed = slice_frame_table(&marked, &pts, &pts[..4], 2.0 / 32.0);
        assert!(!trimmed.is_empty() && build_clip_frames(&pts[..4], Some(&trimmed)).unconfirmed);
        let counts = count_frame_table(&marked);
        assert_eq!((counts.source_frames, counts.uncaptured, counts.misaligned), (6, 0, 0));
        assert_eq!(counts.confirmed_misses(&marked), None);
        assert_eq!(count_frame_table(&[]).confirmed_misses(&[]), None);

        let plain: Vec<_> = (0..6).map(|k| row(k, false)).collect();
        assert_eq!(decode_frames(&encode_frames(&plain)).unwrap(), plain);
        assert!(!build_clip_frames(&pts, Some(&plain)).unconfirmed);
        let counts = count_frame_table(&plain);
        assert_eq!((counts.uncaptured, counts.misaligned), (1, 1));
        assert_eq!(counts.confirmed_misses(&plain), Some(1));
        assert_eq!(count_frame_table(&plain[..2]).confirmed_misses(&plain[..2]), Some(0));
    }

    #[test]
    fn roundtrips_7_element_video_frames_json_and_rejects_unusable_object() {
        let frames = vec![
            StoredFrame {
                media_time: 1.0,
                frame_index: 0,
                captured: true,
                verified: FrameVerify::Unknown,
                misaligned: false,
                after_seek: false,
                paused: false,
                unconfirmed: false,
                presented_frames: Some(10),
                anime_gap_missing: None,
            },
            StoredFrame {
                media_time: 1.0417,
                frame_index: 2,
                captured: false,
                verified: FrameVerify::Changed,
                misaligned: true,
                after_seek: false,
                paused: false,
                unconfirmed: false,
                presented_frames: Some(11),
                anime_gap_missing: Some(2),
            },
        ];
        let encoded = encode_frames(&frames);
        let decoded = decode_frames(&encoded).expect("valid array");
        assert_eq!(decoded, frames);
        assert!(decode_frames(r#"{"unusable":"diverged","frames":[]}"#).is_none());
    }

    #[test]
    fn detects_measured_and_estimated_clip_gaps() {
        let p = 1.0 / 24.0;
        let frames = vec![
            StoredFrame {
                media_time: 0.0,
                frame_index: 0,
                captured: true,
                verified: FrameVerify::Unknown,
                misaligned: false,
                after_seek: false,
                paused: false,
                unconfirmed: false,
                presented_frames: Some(100),
                anime_gap_missing: None,
            },
            StoredFrame {
                media_time: p,
                frame_index: 2,
                captured: true,
                verified: FrameVerify::Unknown,
                misaligned: false,
                after_seek: false,
                paused: false,
                unconfirmed: false,
                presented_frames: Some(101),
                anime_gap_missing: None,
            },
            // 2 frames missing between index 1 and 2
            StoredFrame {
                media_time: p * 4.0,
                frame_index: 8,
                captured: true,
                verified: FrameVerify::Unknown,
                misaligned: false,
                after_seek: false,
                paused: false,
                unconfirmed: false,
                presented_frames: Some(104),
                anime_gap_missing: None,
            },
            StoredFrame {
                media_time: p * 5.0,
                frame_index: 10,
                captured: true,
                verified: FrameVerify::Unknown,
                misaligned: false,
                after_seek: false,
                paused: false,
                unconfirmed: false,
                presented_frames: Some(105),
                anime_gap_missing: None,
            },
        ];
        let gaps = find_clip_gaps(&frames);
        assert_eq!(gaps.len(), 1);
        assert_eq!(gaps[0].after_index, 1);
        assert_eq!(gaps[0].missing, 2);
        assert!(gaps[0].measured);
        assert_eq!(gaps[0].anime_missing, Some(2));
    }

    #[test]
    fn matches_24fps_source_frames_to_60fps_capture_with_100pct_accuracy() {
        let period_ms = 1000.0 / 24.0;
        let source: Vec<SourceFrame> = (0..30)
            .map(|k| SourceFrame {
                media_time: (k as f64) / 24.0,
                display_at: 1000.0 + (k as f64) * period_ms,
                presented_at: None,
                called_at: None,
                seek_id: None,
                presented_frames: Some(k as i64),
                thumb: None,
            })
            .collect();
        let drawn_at: Vec<f64> = (0..80)
            .map(|j| 995.0 + (j as f64) * (1000.0 / 60.0))
            .collect();
        let matched = match_frames(&source, &drawn_at, None).expect("matched");
        assert!(matched.len() >= 28);
        assert!(matched.iter().all(|m| m.captured));

        // Verify unestimated gap has anime_missing == 0 (never inflated by technical gap count)
        let p = 1.0 / 24.0;
        let unestimated_gap_table = vec![
            StoredFrame { media_time: 0.0, frame_index: 0, captured: true, verified: FrameVerify::Unknown, misaligned: false, after_seek: false, paused: false, unconfirmed: false, presented_frames: None, anime_gap_missing: None },
            StoredFrame { media_time: p, frame_index: 2, captured: true, verified: FrameVerify::Unknown, misaligned: false, after_seek: false, paused: false, unconfirmed: false, presented_frames: None, anime_gap_missing: None },
            StoredFrame { media_time: p * 5.0, frame_index: 10, captured: true, verified: FrameVerify::Unknown, misaligned: false, after_seek: false, paused: false, unconfirmed: false, presented_frames: None, anime_gap_missing: None },
            StoredFrame { media_time: p * 6.0, frame_index: 12, captured: true, verified: FrameVerify::Unknown, misaligned: false, after_seek: false, paused: false, unconfirmed: false, presented_frames: None, anime_gap_missing: None },
        ];
        let c = count_frame_table(&unestimated_gap_table);
        assert_eq!(c.unreported, 3);
        assert_eq!(c.anime_missing, 0);
    }

    #[test]
    fn steady_sequence_bitrate_and_divergence_match_electron() {
        // Steady 24fps sequence (8 frames) passes, whereas a 3-frame burst gap fails
        let steady: Vec<f64> = (0..8).map(|i| (i as f64) / 24.0).collect();
        assert!(is_steady_sequence(&steady));
        let mut gapped = steady.clone();
        gapped[7] = gapped[6] + 3.0 / 24.0;
        assert!(!is_steady_sequence(&gapped));

        // Bitrate calibration: 24/30fps @ 60 supply -> 12 Mbps; 60fps @ 60 supply -> 24 Mbps
        assert_eq!(video_bitrate_for(60.0, Some(23.976)), 12_000_000);
        assert_eq!(video_bitrate_for(60.0, Some(30.0)), 12_000_000);
        assert_eq!(video_bitrate_for(60.0, Some(60.0)), 24_000_000);

        // Divergence: transient wobble ignored, sustained 1-frame drop detected
        let drawn: Vec<f64> = (0..20).map(|i| 1000.0 + (i as f64) * 20.0).collect();
        let mut pts_ok: Vec<f64> = (0..20).map(|i| (i as f64) * 0.020).collect();
        pts_ok[1] += 0.010; // single transient glitch
        assert_eq!(find_frame_divergence(&drawn, &pts_ok, None), 20);

        let mut pts_drop: Vec<f64> = (0..20).map(|i| (i as f64) * 0.020).collect();
        for p in &mut pts_drop[10..] {
            *p += 0.020; // dropped 1 frame at index 10
        }
        let div = find_frame_divergence(&drawn, &pts_drop, None);
        assert_eq!(div, 10);
    }

    #[test]
    fn slice_frame_table_matches_frame_slice_test_ts() {
        let orig_pts: Vec<f64> = (0..200).map(|i| (i as f64) * 0.03).collect();
        let src_period = 1.0 / 23.976;
        let make_table = |count: usize, every_nth: usize| -> Vec<StoredFrame> {
            (0..count)
                .map(|i| StoredFrame {
                    media_time: (i as f64) * src_period,
                    frame_index: (((i as f64) * src_period) / 0.03).round() as usize,
                    captured: every_nth == 0 || i % every_nth != 0,
                    verified: FrameVerify::Unknown,
                    misaligned: false,
                    after_seek: false,
                    paused: false,
                    unconfirmed: false,
                    presented_frames: None,
                    anime_gap_missing: None,
                })
                .collect()
        };

        let table = make_table(100, 0);
        let trimmed: Vec<f64> = (0..67).map(|i| (i as f64) * 0.03).collect();
        let out = slice_frame_table(&table, &orig_pts, &trimmed, 1.0);
        assert!(!out.is_empty());
        assert!(out[0].media_time >= 1.0 - src_period);
        assert!(out.last().unwrap().media_time <= 3.0 + src_period);
        assert!(out[0].frame_index < 5);

        for f in &out {
            assert!(f.frame_index < trimmed.len());
            let orig = table.iter().find(|o| (o.media_time - f.media_time).abs() < 1e-12).unwrap();
            let expected = orig_pts[orig.frame_index] - 1.0;
            assert!((trimmed[f.frame_index] - expected).abs() <= 0.015 + 1e-9);
        }
        for i in 1..out.len() {
            assert!(out[i].frame_index >= out[i - 1].frame_index);
        }

        // Preserves captured=false marks
        let with_gaps = make_table(100, 5);
        let out_gaps = slice_frame_table(&with_gaps, &orig_pts, &trimmed, 1.0);
        assert!(out_gaps.iter().any(|f| !f.captured));
        assert!(out_gaps.iter().any(|f| f.captured));

        // Trim from 0 keeps all frames
        let full = slice_frame_table(&table, &orig_pts, &orig_pts, 0.0);
        assert_eq!(full.len(), table.len());
        assert_eq!(full[0].frame_index, table[0].frame_index);

        // Re-encoded at 60fps
        let trimmed_60: Vec<f64> = (0..120).map(|i| (i as f64) / 60.0).collect();
        let out_60 = slice_frame_table(&table, &orig_pts, &trimmed_60, 1.0);
        assert!(!out_60.is_empty());
        for i in 1..out_60.len() {
            assert!(out_60[i].frame_index >= out_60[i - 1].frame_index);
        }

        // Empty inputs
        assert!(slice_frame_table(&[], &orig_pts, &orig_pts, 0.0).is_empty());
        assert!(slice_frame_table(&table, &[], &orig_pts, 0.0).is_empty());
        assert!(slice_frame_table(&table, &orig_pts, &[], 0.0).is_empty());

        // Out-of-range frame indices dropped safely
        let broken = vec![
            StoredFrame { media_time: 0.0, frame_index: 9999, captured: true, verified: FrameVerify::Unknown, misaligned: false, after_seek: false, paused: false, unconfirmed: false, presented_frames: None, anime_gap_missing: None },
            StoredFrame { media_time: 0.08, frame_index: 2, captured: true, verified: FrameVerify::Unknown, misaligned: false, after_seek: false, paused: false, unconfirmed: false, presented_frames: None, anime_gap_missing: None },
        ];
        let cleaned = slice_frame_table(&broken, &orig_pts, &orig_pts, 0.0);
        assert_eq!(cleaned.len(), 1);
        assert!((cleaned[0].media_time - 0.08).abs() < 1e-12);
    }
}

/// Re-maps a clip's `StoredFrame` table onto a trimmed video's PTS array, preserving `media_time`,
/// `captured`, `verified`, `misaligned`, `presented_frames`, and `anime_gap_missing`.
/// Direct port of `app/src/main/video/frame-slice.ts`.
pub fn slice_frame_table(
    table: &[StoredFrame],
    original_pts: &[f64],
    trimmed_pts: &[f64],
    in_sec: f64,
) -> Vec<StoredFrame> {
    if table.is_empty() || original_pts.is_empty() || trimmed_pts.is_empty() {
        return Vec::new();
    }
    const EPS: f64 = 0.001;
    let last_pts = *trimmed_pts.last().unwrap();
    let mut out = Vec::new();
    for f in table {
        if f.frame_index >= original_pts.len() {
            continue;
        }
        let shifted = original_pts[f.frame_index] - in_sec;
        if shifted < -EPS || shifted > last_pts + EPS {
            continue;
        }
        let mut next = f.clone();
        next.frame_index = nearest_pts_index(trimmed_pts, shifted);
        out.push(next);
    }
    out
}

fn nearest_pts_index(pts: &[f64], t: f64) -> usize {
    let mut lo = 0usize;
    let mut hi = pts.len() - 1;
    while lo < hi {
        let mid = (lo + hi) >> 1;
        if pts[mid] < t {
            lo = mid + 1;
        } else {
            hi = mid;
        }
    }
    if lo > 0 && (pts[lo - 1] - t).abs() <= (pts[lo] - t).abs() {
        return lo - 1;
    }
    lo
}
