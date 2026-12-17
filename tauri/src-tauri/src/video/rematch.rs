//! Phase-2 frame-accuracy refinement:
//! - `refine_by_thumbnails`: direct port of `app/src/main/video/frame-thumbs.ts` (non-DRM)
//! - `align_whole_recording`: direct port of `app/src/main/video/frame-align.ts` (DRM Viterbi DP)
//! - `rematch_from_pictures`: direct port of `app/src/main/video/frame-rematch.ts`

use std::collections::HashMap;

use base64::Engine as _;

use crate::video::frames::{
    collapse_duplicate_reports, match_frames_detailed, median_interval, signatures_differ,
    SourceFrame, StoredFrame,
};

// ── frame-thumbs.ts constants ──
const CANDIDATE_SPAN: isize = 2;
const DECIDE_MARGIN: f64 = 0.02;
const SAME_PICTURE: f64 = 0.995;

// ── frame-align.ts constants ──
const TIME_TOLERANCE_MS: f64 = 6.0;
const STAY_ON_CHANGE: f64 = 6.0;
const ADVANCE_WITHOUT_CHANGE: f64 = 1.0;
const CANDIDATE_FRAMES: isize = 3;
const TYPICAL_DELAY_MS: f64 = 22.0;
const DELAY_SPREAD_MS: f64 = 5.0;
const DELAY_PRIOR: f64 = 3.0;
const SEARCH_BELOW_MS: i64 = 10;
/// `align_whole_recording` penalizes advancing a source frame when consecutive captured frames
/// look identical (`ADVANCE_WITHOUT_CHANGE`). That assumption only holds when capture genuinely
/// oversamples the video (e.g. constant 60fps capture of 24/30fps anime). Event-driven WGC
/// delivers ~1 frame per video frame (`ratio ~= 1.0`), so on anime (held drawings on 2s/3s)
/// running the DP on a ~1:1 stream merges consecutive WGC captures onto one source frame and
/// falsely marks 20-25% of captured frames as `uncaptured`.
const MIN_OVERSAMPLE_RATIO_FOR_ALIGN: f64 = 1.5;

pub fn decode_thumb(b64: Option<&str>) -> Option<Vec<u8>> {
    let raw = b64?;
    if raw.is_empty() {
        return None;
    }
    base64::engine::general_purpose::STANDARD.decode(raw).ok()
}

fn normalize_pixels(pixels: &[u8]) -> Option<Vec<f64>> {
    let n = pixels.len();
    if n == 0 {
        return None;
    }
    let mean = pixels.iter().map(|&p| f64::from(p)).sum::<f64>() / (n as f64);
    let mut out = Vec::with_capacity(n);
    let mut norm_sq = 0.0;
    for &p in pixels {
        let d = f64::from(p) - mean;
        norm_sq += d * d;
        out.push(d);
    }
    if norm_sq == 0.0 {
        return None;
    }
    let norm = norm_sq.sqrt();
    for v in &mut out {
        *v /= norm;
    }
    Some(out)
}

fn cosine_sim(a: &[f64], b: &[f64]) -> f64 {
    a.iter().zip(b.iter()).map(|(x, y)| x * y).sum()
}

pub struct ThumbRefineResult {
    pub matches: Vec<StoredFrame>,
    pub moved: usize,
    pub decided: usize,
}

/// Refines time-matched `StoredFrame` rows against source-frame 32×32 grayscale thumbnails.
/// Direct port of `refineByThumbnails` in `app/src/main/video/frame-thumbs.ts`, extended with
/// optional boundary neighbors (just before/after `matches`) so head/tail frames cannot silently
/// match an out-of-window neighbor and pre-start / post-stop uncaptured boundary ghosts are trimmed.
pub fn refine_by_thumbnails(
    matches: &[StoredFrame],
    thumbs: &HashMap<u64, String>,
    signatures: &[Vec<u8>],
) -> ThumbRefineResult {
    refine_by_thumbnails_with_neighbors(matches, thumbs, signatures, &[], &[])
}

fn refine_by_thumbnails_with_neighbors(
    matches: &[StoredFrame],
    thumbs: &HashMap<u64, String>,
    signatures: &[Vec<u8>],
    leading_neighbors: &[Vec<f64>],
    trailing_neighbors: &[Vec<f64>],
) -> ThumbRefineResult {
    let sig_len = signatures.first().map(|s| s.len()).unwrap_or(0);
    let own: Vec<Option<Vec<f64>>> = matches
        .iter()
        .map(|m| {
            let b64 = thumbs.get(&m.media_time.to_bits()).map(String::as_str);
            let t = decode_thumb(b64)?;
            if t.len() == sig_len {
                normalize_pixels(&t)
            } else {
                None
            }
        })
        .collect();

    let mut sig_cache: HashMap<usize, Option<Vec<f64>>> = HashMap::new();

    let mut out = matches.to_vec();
    let mut moved = 0usize;
    let mut decided = 0usize;

    for k in 0..out.len() {
        let Some(ref t) = own[k] else {
            continue;
        };
        let has_inner_diff = [k.checked_sub(1), k.checked_add(1)]
            .into_iter()
            .flatten()
            .filter_map(|idx| own.get(idx).and_then(|o| o.as_ref()))
            .any(|r| cosine_sim(r, t) < SAME_PICTURE);
        let has_leading_diff = k == 0
            && leading_neighbors
                .last()
                .is_some_and(|r| cosine_sim(r, t) < SAME_PICTURE);
        let has_trailing_diff = k + 1 == out.len()
            && trailing_neighbors
                .first()
                .is_some_and(|r| cosine_sim(r, t) < SAME_PICTURE);
        if !has_inner_diff && !has_leading_diff && !has_trailing_diff {
            continue;
        }

        let mut rivals: Vec<&[f64]> = Vec::new();
        for delta in -CANDIDATE_SPAN..=CANDIDATE_SPAN {
            if delta == 0 {
                continue;
            }
            let j = (k as isize) + delta;
            if j >= 0 && (j as usize) < own.len() {
                if let Some(ref r) = own[j as usize] {
                    if cosine_sim(r, t) < SAME_PICTURE {
                        rivals.push(r.as_slice());
                    }
                }
            } else if j < 0 {
                let back = (-j) as usize;
                if back <= leading_neighbors.len() {
                    let r = &leading_neighbors[leading_neighbors.len() - back];
                    if cosine_sim(r, t) < SAME_PICTURE {
                        rivals.push(r.as_slice());
                    }
                }
            } else {
                let ahead = (j as usize) - own.len();
                if let Some(r) = trailing_neighbors.get(ahead) {
                    if cosine_sim(r, t) < SAME_PICTURE {
                        rivals.push(r.as_slice());
                    }
                }
            }
        }
        if rivals.is_empty() {
            continue;
        }

        let floor = if k > 0 { out[k - 1].frame_index } else { 0 };
        let cur = out[k].frame_index;

        let mut margin_at = |c: usize| -> f64 {
            let s_opt = sig_cache
                .entry(c)
                .or_insert_with(|| signatures.get(c).and_then(|s| normalize_pixels(s)))
                .as_deref();
            let Some(s) = s_opt else {
                return f64::NEG_INFINITY;
            };
            let max_rival = rivals
                .iter()
                .map(|r| cosine_sim(s, r))
                .fold(f64::NEG_INFINITY, f64::max);
            cosine_sim(s, t) - max_rival
        };

        let cur_margin = margin_at(cur);
        if cur >= floor && cur_margin > DECIDE_MARGIN {
            decided += 1;
            continue;
        }

        let c_lo = floor.max(cur.saturating_sub(CANDIDATE_SPAN as usize));
        let c_hi = (cur + CANDIDATE_SPAN as usize).min(signatures.len().saturating_sub(1));
        let mut best: Option<usize> = None;
        let mut best_margin = f64::NEG_INFINITY;
        for c in c_lo..=c_hi {
            let m = margin_at(c);
            if m > best_margin {
                best_margin = m;
                best = Some(c);
            }
        }

        match best {
            Some(b) if best_margin > DECIDE_MARGIN => {
                decided += 1;
                if b != cur || !out[k].captured {
                    out[k].frame_index = b;
                    out[k].captured = true;
                    moved += 1;
                }
            }
            _ => {
                if out[k].captured && cur_margin < -DECIDE_MARGIN {
                    decided += 1;
                    out[k].captured = false;
                    if k > 0 {
                        out[k].frame_index = out[k - 1].frame_index;
                    }
                    moved += 1;
                }
            }
        }
    }

    for k in 1..out.len() {
        if out[k].frame_index < out[k - 1].frame_index {
            out[k].frame_index = out[k - 1].frame_index;
            out[k].captured = false;
            moved += 1;
        }
    }

    // Trim pre-recording boundary ghosts: if row 0 is uncaptured at frame 0 while the next row
    // actually occupies frame 0, row 0 finished before recording captured its first frame.
    while out.len() > 1
        && !out[0].captured
        && out[0].frame_index == 0
        && out[1].frame_index == 0
    {
        out.remove(0);
    }

    // Trim post-recording boundary ghosts: if the final row is uncaptured at the last encoded
    // frame while the preceding row already occupies that final frame, recording stopped before it.
    let last_sig_idx = signatures.len().saturating_sub(1);
    while out.len() > 1 {
        let last = out.len() - 1;
        if !out[last].captured
            && out[last].frame_index == last_sig_idx
            && out[last - 1].frame_index == last_sig_idx
        {
            out.pop();
        } else {
            break;
        }
    }

    ThumbRefineResult {
        matches: out,
        moved,
        decided,
    }
}

pub struct AlignResult {
    pub matches: Vec<StoredFrame>,
    pub delay_ms: i64,
    pub moved: usize,
}

struct Alignment {
    frame_of: Vec<usize>,
    cost: f64,
}

fn run_viterbi_align(
    starts: &[f64],
    ends: &[f64],
    drawn_at: &[f64],
    changed: &[bool],
    delay_ms: f64,
) -> Alignment {
    let n = starts.len();
    let m = drawn_at.len();
    let time_cost = |i: usize, f: usize| -> f64 {
        let x = drawn_at[i] - delay_ms;
        let d = if x < starts[f] {
            starts[f] - x
        } else if x >= ends[f] {
            x - ends[f]
        } else {
            0.0
        };
        let ratio = d / TIME_TOLERANCE_MS;
        ratio * ratio
    };

    let mut los: Vec<usize> = vec![0; m];
    let mut costs: Vec<Vec<f64>> = Vec::with_capacity(m);
    let mut backs: Vec<Vec<isize>> = Vec::with_capacity(m);
    let mut guess: usize = 0;

    for i in 0..m {
        while guess + 1 < n && starts[guess + 1] <= drawn_at[i] - delay_ms {
            guess += 1;
        }
        let mut lo = (guess as isize - CANDIDATE_FRAMES).max(0) as usize;
        let hi = (guess + CANDIDATE_FRAMES as usize).min(n - 1);
        let mut cost = vec![f64::INFINITY; hi - lo + 1];
        let mut back = vec![-1isize; hi - lo + 1];
        let mut reached = false;

        for f in lo..=hi {
            if i == 0 {
                cost[f - lo] = time_cost(0, f);
                reached = true;
                continue;
            }
            let plo = los[i - 1];
            let prev = &costs[i - 1];
            let mut best = f64::INFINITY;
            let mut from = -1isize;
            let pf_hi = f.min(plo + prev.len() - 1);
            if pf_hi >= plo {
                for pf in plo..=pf_hi {
                    let pc = prev[pf - plo];
                    if !pc.is_finite() {
                        continue;
                    }
                    let step = if changed[i] && pf == f {
                        STAY_ON_CHANGE
                    } else if !changed[i] && f > pf {
                        ADVANCE_WITHOUT_CHANGE * ((f - pf) as f64)
                    } else {
                        0.0
                    };
                    if pc + step < best {
                        best = pc + step;
                        from = pf as isize;
                    }
                }
            }
            if from >= 0 {
                cost[f - lo] = best + time_cost(i, f);
                back[f - lo] = from;
                reached = true;
            }
        }

        if !reached {
            lo = los[i - 1];
            let prev = &costs[i - 1];
            cost = prev
                .iter()
                .enumerate()
                .map(|(k, &c)| c + time_cost(i, lo + k))
                .collect();
            back = (0..prev.len()).map(|k| (lo + k) as isize).collect();
        }
        los[i] = lo;
        costs.push(cost);
        backs.push(back);
    }

    let last = &costs[m - 1];
    let mut end_idx = 0usize;
    for k in 1..last.len() {
        if last[k] < last[end_idx] {
            end_idx = k;
        }
    }
    let mut frame_of = vec![0usize; m];
    let mut f = (los[m - 1] + end_idx) as isize;
    for i in (0..m).rev() {
        let fu = f.max(0) as usize;
        frame_of[i] = fu;
        f = backs[i][fu - los[i]];
    }

    Alignment {
        frame_of,
        cost: last[end_idx],
    }
}

/// Whole-recording Viterbi DP alignment for DRM streams without source thumbnails.
/// Direct port of `alignWholeRecording` in `app/src/main/video/frame-align.ts`.
pub fn align_whole_recording(
    rows: &[StoredFrame],
    source: &[SourceFrame],
    drawn_at: &[f64],
    changed: &[bool],
    search_range_ms: (i64, i64),
    period_ms: f64,
) -> Option<AlignResult> {
    if rows.is_empty() || drawn_at.is_empty() || changed.len() != drawn_at.len() {
        return None;
    }
    if period_ms < median_interval(drawn_at, false) * MIN_OVERSAMPLE_RATIO_FOR_ALIGN {
        return None;
    }

    let frames = collapse_duplicate_reports(source);
    if frames.is_empty() {
        return None;
    }
    let starts: Vec<f64> = frames.iter().map(|f| f.display_at).collect();
    let ends: Vec<f64> = starts
        .iter()
        .enumerate()
        .map(|(k, &s)| {
            if k + 1 < starts.len() {
                starts[k + 1]
            } else {
                let prev_step = k.checked_sub(1).map(|p| s - starts[p]).unwrap_or(0.0);
                s + if prev_step != 0.0 { prev_step } else { period_ms }
            }
        })
        .collect();

    let mut best: Option<(Alignment, f64, i64)> = None;
    for delay_ms in (search_range_ms.0 - SEARCH_BELOW_MS)..=search_range_ms.1 {
        let a = run_viterbi_align(&starts, &ends, drawn_at, changed, delay_ms as f64);
        let d_prior = ((delay_ms as f64) - TYPICAL_DELAY_MS) / DELAY_SPREAD_MS;
        let cost = a.cost + DELAY_PRIOR * d_prior * d_prior;
        if best.as_ref().map_or(true, |b| cost < b.1) {
            best = Some((a, cost, delay_ms));
        }
    }
    let (best_align, _, best_delay) = best?;

    let mut captures_of: HashMap<usize, Vec<usize>> = HashMap::new();
    for (i, &f) in best_align.frame_of.iter().enumerate() {
        captures_of.entry(f).or_default().push(i);
    }
    let frame_of_time: HashMap<u64, usize> = frames
        .iter()
        .enumerate()
        .map(|(k, f)| (f.media_time.to_bits(), k))
        .collect();

    let mut moved = 0usize;
    let mut matches: Vec<StoredFrame> = Vec::with_capacity(rows.len());
    for row in rows {
        let list = frame_of_time
            .get(&row.media_time.to_bits())
            .and_then(|k| captures_of.get(k));
        let prev_fi = matches.last().map(|p| p.frame_index);
        let mut next = row.clone();
        if let Some(indices) = list {
            next.frame_index = indices[(indices.len() - 1) >> 1];
            next.captured = true;
        } else {
            next.frame_index = prev_fi.unwrap_or(row.frame_index);
            next.captured = false;
        }
        if next.frame_index != row.frame_index || next.captured != row.captured {
            moved += 1;
        }
        matches.push(next);
    }

    Some(AlignResult {
        matches,
        delay_ms: best_delay,
        moved,
    })
}

pub enum RematchRefinement {
    Thumbnails { decided: usize, moved: usize },
    WholeRecording { delay_ms: i64, moved: usize },
}

pub struct RematchResult {
    pub matches: Vec<StoredFrame>,
    pub offset_ms: i64,
    pub tied_range_ms: (i64, i64),
    pub refined: Option<RematchRefinement>,
}

/// Complete Phase-2 picture rematch pipeline matching `app/src/main/video/frame-rematch.ts`.
pub fn rematch_from_pictures(
    source: &[SourceFrame],
    drawn_at: &[f64],
    signatures: &[Vec<u8>],
    use_thumbs: bool,
) -> Option<RematchResult> {
    if source.is_empty() || signatures.len() != drawn_at.len() {
        return None;
    }
    let mut changed = vec![false; signatures.len()];
    for k in 1..signatures.len() {
        changed[k] = signatures_differ(&signatures[k - 1], &signatures[k]);
    }

    let rematched = match_frames_detailed(source, drawn_at, Some(&changed))?;
    let mut matches = rematched.matches;
    let mut refined = None;

    if use_thumbs && source.iter().any(|f| f.thumb.is_some()) {
        let sig_len = signatures.first().map(|s| s.len()).unwrap_or(0);
        let thumbs: HashMap<u64, String> = source
            .iter()
            .filter_map(|f| f.thumb.as_ref().map(|t| (f.media_time.to_bits(), t.clone())))
            .collect();
        let decode_norm = |sf: &SourceFrame| -> Option<Vec<f64>> {
            let raw = decode_thumb(sf.thumb.as_deref())?;
            if raw.len() == sig_len {
                normalize_pixels(&raw)
            } else {
                None
            }
        };
        let span = CANDIDATE_SPAN as usize;
        let leading_neighbors: Vec<Vec<f64>> = matches
            .first()
            .and_then(|first| {
                source
                    .iter()
                    .position(|s| s.media_time.to_bits() == first.media_time.to_bits())
            })
            .map(|pos| {
                let start = pos.saturating_sub(span);
                source[start..pos].iter().filter_map(decode_norm).collect()
            })
            .unwrap_or_default();
        let trailing_neighbors: Vec<Vec<f64>> = matches
            .last()
            .and_then(|last| {
                source
                    .iter()
                    .rposition(|s| s.media_time.to_bits() == last.media_time.to_bits())
            })
            .map(|pos| {
                let end = (pos + 1 + span).min(source.len());
                source[(pos + 1)..end]
                    .iter()
                    .filter_map(decode_norm)
                    .collect()
            })
            .unwrap_or_default();
        let r = refine_by_thumbnails_with_neighbors(
            &matches,
            &thumbs,
            signatures,
            &leading_neighbors,
            &trailing_neighbors,
        );
        matches = r.matches;
        refined = Some(RematchRefinement::Thumbnails {
            decided: r.decided,
            moved: r.moved,
        });
    } else if let Some(r) = align_whole_recording(
        &matches,
        source,
        drawn_at,
        &changed,
        rematched.search_range_ms,
        rematched.source_period_ms,
    ) {
        matches = r.matches;
        refined = Some(RematchRefinement::WholeRecording {
            delay_ms: r.delay_ms,
            moved: r.moved,
        });
    }

    Some(RematchResult {
        matches,
        offset_ms: rematched.offset_ms,
        tied_range_ms: rematched.tied_range_ms,
        refined,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::video::frames::FrameVerify;

    fn make_pattern(seed: u8) -> Vec<u8> {
        (0..1024)
            .map(|i| (((i * (usize::from(seed) * 13 + 7)) ^ (usize::from(seed) * 53)) % 256) as u8)
            .collect()
    }

    fn b64(bytes: &[u8]) -> String {
        base64::engine::general_purpose::STANDARD.encode(bytes)
    }

    #[test]
    fn refine_by_thumbnails_fixes_boundary_and_marks_unseen_frames_uncaptured() {
        let p0 = make_pattern(1);
        let p1 = make_pattern(2);
        let p2 = make_pattern(3);
        let p3 = make_pattern(4);

        // Signatures: [p0, p1, p1, p3] (p2 was never captured!)
        let signatures = vec![p0.clone(), p1.clone(), p1.clone(), p3.clone()];
        let mut thumbs = HashMap::new();
        thumbs.insert(0.0f64.to_bits(), b64(&p0));
        thumbs.insert(1.0f64.to_bits(), b64(&p1));
        thumbs.insert(2.0f64.to_bits(), b64(&p2));
        thumbs.insert(3.0f64.to_bits(), b64(&p3));

        // Time-only picked wrong index for row 1 (index 0 -> p0) and assigned row 2 to index 3 (p3)
        let initial = vec![
            StoredFrame {
                media_time: 0.0,
                frame_index: 0,
                captured: true,
                verified: FrameVerify::Unknown,
                misaligned: false,
                presented_frames: None,
                anime_gap_missing: None,
            },
            StoredFrame {
                media_time: 1.0,
                frame_index: 0,
                captured: true,
                verified: FrameVerify::Unknown,
                misaligned: false,
                presented_frames: None,
                anime_gap_missing: None,
            },
            StoredFrame {
                media_time: 2.0,
                frame_index: 3,
                captured: true,
                verified: FrameVerify::Unknown,
                misaligned: false,
                presented_frames: None,
                anime_gap_missing: None,
            },
            StoredFrame {
                media_time: 3.0,
                frame_index: 3,
                captured: true,
                verified: FrameVerify::Unknown,
                misaligned: false,
                presented_frames: None,
                anime_gap_missing: None,
            },
        ];

        let res = refine_by_thumbnails(&initial, &thumbs, &signatures);
        // Row 1 moved to index 1 (p1)
        assert_eq!(res.matches[1].frame_index, 1);
        assert!(res.matches[1].captured);
        // Row 2 has no matching signature and cur (p3) clearly matches rival -> marked uncaptured
        assert!(!res.matches[2].captured);
        assert_eq!(res.matches[2].frame_index, 1);
        // Row 3 stays on p3
        assert_eq!(res.matches[3].frame_index, 3);
        assert!(res.matches[3].captured);
    }

    #[test]
    fn align_whole_recording_skips_60fps_sources() {
        let period_ms = 1000.0 / 59.94;
        let source: Vec<SourceFrame> = (0..10)
            .map(|k| SourceFrame {
                media_time: (k as f64) * period_ms / 1000.0,
                display_at: 1000.0 + (k as f64) * period_ms,
                presented_frames: Some(k as i64),
                thumb: None,
            })
            .collect();
        let drawn_at: Vec<f64> = (0..10).map(|i| 1000.0 + (i as f64) * 19.0).collect();
        let changed = vec![true; 10];
        let rows = match_frames_detailed(&source, &drawn_at, Some(&changed))
            .unwrap()
            .matches;
        assert!(
            align_whole_recording(&rows, &source, &drawn_at, &changed, (0, 20), period_ms).is_none()
        );
    }

    #[test]
    fn rematch_skips_viterbi_align_on_1_to_1_wgc_anime_and_keeps_zero_uncaptured() {
        // Reproduces real 29.97fps DRM anime captured 1:1 by WGC on a 200Hz display:
        // WGC intervals [30, 32, 38]ms have median 32.0ms (< 33.367ms source period),
        // and anime holds drawings on 3s (2/3 of frames have identical pixels).
        let period_ms = 1000.0 / 29.97;
        let n = 60usize;
        let source: Vec<SourceFrame> = (0..n)
            .map(|k| SourceFrame {
                media_time: (k as f64) * period_ms / 1000.0,
                display_at: 10_000.0 + (k as f64) * period_ms,
                presented_frames: Some(k as i64),
                thumb: None,
            })
            .collect();
        let jitter = [0.0, -3.3, -4.7];
        let drawn_at: Vec<f64> = (0..n)
            .map(|k| 10_000.0 + (k as f64) * period_ms + 24.0 + jitter[k % 3])
            .collect();
        let signatures: Vec<Vec<u8>> = (0..n).map(|k| make_pattern((k / 3 + 1) as u8)).collect();

        let res = rematch_from_pictures(&source, &drawn_at, &signatures, true).expect("rematch");
        assert!(
            res.refined.is_none(),
            "1:1 WGC capture must not invoke oversampled Viterbi DP aligner"
        );
        let uncaptured = res.matches.iter().filter(|m| !m.captured).count();
        assert_eq!(
            uncaptured, 0,
            "every captured frame must stay captured without false drops"
        );
    }

    #[test]
    fn refine_trims_pre_start_ghost_and_fixes_tail_using_out_of_window_neighbors() {
        // Video captured patterns [p1, p2, p3, p4] (4 frames: indices 0..3).
        // Pre-start source frame p0 ended before frame 0, while trailing frame p4 sits just
        // outside time-matched rows [p0, p1, p2, p3] -> previously row 0 stayed as a false
        // uncaptured ghost and row 3 silently stayed on frame 3 (which actually holds p4!).
        let p0 = make_pattern(10);
        let p1 = make_pattern(20);
        let p2 = make_pattern(30);
        let p3 = make_pattern(40);
        let p4 = make_pattern(50);

        let signatures = vec![p1.clone(), p2.clone(), p3.clone(), p4.clone()];
        let mut thumbs = HashMap::new();
        thumbs.insert(0.0f64.to_bits(), b64(&p0));
        thumbs.insert(1.0f64.to_bits(), b64(&p1));
        thumbs.insert(2.0f64.to_bits(), b64(&p2));
        thumbs.insert(3.0f64.to_bits(), b64(&p3));

        let initial: Vec<StoredFrame> = (0..4)
            .map(|i| StoredFrame {
                media_time: i as f64,
                frame_index: i,
                captured: true,
                verified: FrameVerify::Unknown,
                misaligned: false,
                presented_frames: Some(i as i64),
                anime_gap_missing: None,
            })
            .collect();

        let trailing = vec![normalize_pixels(&p4).unwrap()];
        let res = refine_by_thumbnails_with_neighbors(&initial, &thumbs, &signatures, &[], &trailing);

        // Pre-start ghost p0 is trimmed; remaining rows p1, p2, p3 map 1:1 to frames 0, 1, 2
        assert_eq!(res.matches.len(), 3);
        assert_eq!(res.matches[0].media_time, 1.0);
        assert_eq!(res.matches[0].frame_index, 0);
        assert!(res.matches[0].captured);
        assert_eq!(res.matches[1].media_time, 2.0);
        assert_eq!(res.matches[1].frame_index, 1);
        assert!(res.matches[1].captured);
        assert_eq!(res.matches[2].media_time, 3.0);
        assert_eq!(res.matches[2].frame_index, 2);
        assert!(res.matches[2].captured);
    }
}
