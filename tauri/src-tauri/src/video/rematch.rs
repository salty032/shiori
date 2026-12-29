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
pub(super) const DECIDE_MARGIN: f64 = 0.02;
pub(super) const SAME_PICTURE: f64 = 0.995;
/// Two browser pictures below this clearly differ. Kept apart from `SAME_PICTURE`: a change right at
/// that line can fall on either side of it once recorded, and must not count as a repeated capture.
const CLEAR_CHANGE: f64 = 0.99;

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

pub(super) fn normalize_pixels(pixels: &[u8]) -> Option<Vec<f64>> {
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

pub(super) fn cosine_sim(a: &[f64], b: &[f64]) -> f64 {
    a.iter().zip(b.iter()).map(|(x, y)| x * y).sum()
}

// Both changes must be closer to each other than to no change.
// Constant or repeated pictures provide no evidence of the position.
fn changes_agree(a: &[f64], b: &[f64], x: &[f64], y: &[f64]) -> bool {
    let (mut source, mut recorded, mut error) = (0.0_f64, 0.0_f64, 0.0_f64);
    for ((a, b), (x, y)) in a.iter().zip(b).zip(x.iter().zip(y)) {
        let u = a - b;
        let v = x - y;
        source += u * u;
        recorded += v * v;
        error += (u - v) * (u - v);
    }
    error < source.min(recorded)
}

// Compare normalized pixels directly: 1 - cosine can round above zero
// even for identical thumbnails. A held drawing must leave the clock alone.
fn squared_distance(a: &[f64], b: &[f64]) -> f64 {
    a.iter().zip(b).map(|(x, y)| (x - y).powi(2)).sum()
}

pub struct ThumbRefineResult {
    pub matches: Vec<StoredFrame>,
    pub moved: usize,
    pub decided: usize,
    clock: Option<ClockReport>,
}

#[derive(Debug)]
pub struct ClockReport {
    pub delay_ms: f64,
    pub samples: usize,
    pub sections: [Option<f64>; 5],
    pub drift: [Option<bool>; 5],
    pub recovered: usize,
    // Browser counter nearest to each capture under the measured delay.
    pub(super) capture_owners: Vec<Option<i64>>,
    edge_delays: [f64; 2],
    subtle: bool,
}

// Diagnostic hint only. A sparse section can have a pair of matching
// transitions even when there are too few samples for a section median.
fn section_drift(samples: &[f64], median: f64, period: f64) -> Option<bool> {
    if samples.len() < 2 {
        return None;
    }
    let threshold = period / 3.0;
    Some(samples.windows(2).any(|pair| {
        let a = pair[0] - median;
        let b = pair[1] - median;
        (a >= threshold && b >= threshold) || (a <= -threshold && b <= -threshold)
    }))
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
    let ordered: Vec<_> = matches.iter().map(|m| thumbs.get(&m.media_time.to_bits()).map(String::as_str)).collect();
    refine_by_thumbnails_with_neighbors(matches, &ordered, signatures, &[], &[], None)
}

struct CaptureTiming<'a> {
    source: &'a [SourceFrame],
    indices: &'a [usize],
    drawn: &'a [f64],
    offset: f64,
    period: f64,
}

impl CaptureTiming<'_> {
    fn skipped_before(&self, j: usize) -> bool {
        let Some(prev) = j.checked_sub(1).map(|i| &self.source[i]) else { return false };
        let current = &self.source[j];
        prev.seek_id == current.seek_id
            && prev.presented_frames.zip(current.presented_frames)
                .is_some_and(|(p, n)| n.checked_sub(p).is_some_and(|gap| gap > 1))
    }

    // Measure this recording's display-to-capture delay from picture transitions.
    // Matching both sides avoids treating every copy of a held drawing as a clock.
    fn measured_delay(
        &self,
        own: &[Option<Vec<f64>>],
        recorded: &[Option<Vec<f64>>],
    ) -> Option<ClockReport> {
        self.transition_delay(own, recorded, false)
    }

    fn transition_delay(
        &self,
        own: &[Option<Vec<f64>>],
        recorded: &[Option<Vec<f64>>],
        subtle: bool,
    ) -> Option<ClockReport> {
        let mut delays = Vec::new();
        let mut sections: [Vec<f64>; 5] = Default::default();
        for (k, pair) in own.windows(2).enumerate() {
            let (Some(a), Some(b)) = (&pair[0], &pair[1]) else { continue };
            let change = if subtle {
                let separation = squared_distance(a, b);
                if separation == 0.0 {
                    continue;
                }
                separation
            } else {
                if cosine_sim(a, b) >= SAME_PICTURE {
                    continue;
                }
                0.0
            };
            let display = self.source[self.indices[k + 1]].display_at;
            let lo = self.drawn.partition_point(|&t| t < display - 100.0).max(1);
            let hi = self.drawn.partition_point(|&t| t <= display + 200.0);
            let mut found = None;
            for i in lo..hi {
                let (Some(x), Some(y)) = (&recorded[i - 1], &recorded[i]) else { continue };
                if subtle {
                    // Even a small change can identify a transition if both
                    // errors are below half its size and the match is unique.
                    if 4.0 * squared_distance(a, x) >= change
                        || 4.0 * squared_distance(b, y) >= change
                        || cosine_sim(a, x).min(cosine_sim(b, y)) < CLOCK_SIMILARITY
                    {
                        continue;
                    }
                } else {
                    let score = cosine_sim(a, x).min(cosine_sim(b, y));
                    if score < CLOCK_SIMILARITY || cosine_sim(x, y) >= SAME_PICTURE
                        || score - cosine_sim(a, y).max(cosine_sim(b, x)) < DECIDE_MARGIN
                    {
                        continue;
                    }
                }
                if found.is_some() {
                    found = None;
                    break;
                }
                found = Some(i);
            }
            if let Some(i) = found {
                // With a missing report the first capture that resembles b
                // can still be the intervening picture. Don't use that edge
                // to time the entire clip if the next capture fits b better.
                // It may itself belong to another report, so don't promote it.
                if self.skipped_before(self.indices[k + 1])
                    && recorded.get(i + 1).and_then(Option::as_deref).is_some_and(|next| {
                        self.drawn[i + 1] - self.drawn[i] < self.period
                            && recorded[i].as_deref().is_some_and(|image|
                                cosine_sim(b, next) - cosine_sim(b, image) >= DECIDE_MARGIN)
                    })
                {
                    continue;
                }
                let delay = self.drawn[i] - display;
                delays.push(delay);
                // Five equal spans of elapsed time, not five groups of pictures.
                // For subtle changes we also require evidence across the clip.
                let duration = self.drawn[self.drawn.len() - 1] - self.drawn[0];
                if duration > 0.0 {
                    let part = ((self.drawn[i] - self.drawn[0]) * 5.0 / duration) as usize;
                    sections[part.min(4)].push(delay);
                }
            }
        }
        if !subtle && delays.is_empty() {
            return self.transition_delay(own, recorded, true);
        }
        if delays.len() < 3 {
            return None;
        }
        let edge_delays = [0, delays.len() - 3].map(|start| {
            let mut sample = [delays[start], delays[start + 1], delays[start + 2]];
            sample.sort_by(f64::total_cmp);
            sample[1]
        });
        let mid = delays.len() / 2;
        let median = *delays.select_nth_unstable_by(mid, f64::total_cmp).1;
        // A dispersed set of transitions cannot establish a single clock.
        let close = delays.iter().filter(|&&d| (d - median).abs() < self.period / 2.0).count();
        // A few similar pictures in one scene cannot set the clock for the whole clip.
        if subtle && sections.iter().any(|part| {
            let near = part.iter().filter(|&&d| (d - median).abs() < self.period / 2.0).count();
            near < 3 || near * 2 <= part.len()
        }) {
            return None;
        }
        (close >= 3 && close * 2 > delays.len()).then(|| ClockReport {
            delay_ms: median,
            samples: delays.len(),
            // Inspect consecutive samples before selecting medians reorders them.
            drift: sections.each_ref().map(|s| section_drift(s, median, self.period)),
            sections: sections.map(|mut values| {
                let mid = values.len() / 2;
                (values.len() >= 3).then(|| *values.select_nth_unstable_by(mid, f64::total_cmp).1)
            }),
            recovered: 0,
            capture_owners: Vec::new(),
            edge_delays,
            subtle,
        })
    }

    fn select_by_clock(
        &self,
        rows: &mut Vec<StoredFrame>,
        own: &[Option<Vec<f64>>],
        signatures: &[Vec<u8>],
        cache: &mut HashMap<usize, Option<Vec<f64>>>,
        first: usize,
    ) -> Option<(usize, ClockReport)> {
        if own.iter().any(Option::is_none)
            || self.drawn.windows(2).any(|w| w[1] < w[0])
        {
            return None;
        }
        let recorded: Vec<_> = signatures.iter().enumerate().map(|(i, pixels)| {
            cache.remove(&i).unwrap_or_else(|| normalize_pixels(pixels))
        }).collect();
        let mut report = self.measured_delay(own, &recorded)?;
        let delay = report.delay_ms;
        // Assign each capture only once, including notifications beyond the trim.
        let mut picks = vec![None; self.source.len()];
        // Display estimates can coincide or briefly reverse at a seek. Search
        // the ordered capture clock instead of assuming ordered estimates.
        let mut owners = vec![None; self.drawn.len()];
        let half = self.period / 2.0;
        for (j, frame) in self.source.iter().enumerate() {
            let target = frame.display_at + delay;
            let start = self.drawn.partition_point(|&t| t <= target - half);
            for (i, &t) in self.drawn.iter().enumerate().skip(start) {
                if t >= target + half {
                    break;
                }
                let d = (t - target).abs();
                if owners[i].is_none_or(|(_, old)| d < old) {
                    owners[i] = Some((j, d));
                }
            }
        }
        for (i, owner) in owners.iter().enumerate() {
            if let Some((j, d)) = *owner {
                if picks[j].is_none_or(|(_, old)| d < old) {
                    picks[j] = Some((i, d));
                }
            }
        }
        // A clock match may still show a neighbouring drawing. Equal
        // scores on a held drawing are not evidence against the time match.
        let agrees_within = |span: usize, q: usize, image: &[f64], score: f64| {
            own[q.saturating_sub(span)..(q + span + 1).min(own.len())].iter().flatten()
                .all(|other| cosine_sim(image, other) <= score + DECIDE_MARGIN)
        };
        let agrees = |q: usize, image: &[f64], score: f64| agrees_within(1, q, image, score);
        let compressed_landing = |row: &StoredFrame, q: usize| {
            let j = self.indices[q];
            row.after_seek && self.source.get(j + 1).is_some_and(|next|
                next.display_at - self.source[j].display_at < half)
        };
        // A missing successor can leave the landing with the next picture's
        // thumbnail. Only trust this correction for a gap on the other side.
        let missed_predecessor = |j: usize| {
            let counter = |i: usize| self.source.get(i)?.presented_frames;
            let Some(prev) = j.checked_sub(1).and_then(counter) else { return false };
            let Some(now) = counter(j) else { return false };
            let Some(next) = counter(j + 1) else { return false };
            now.checked_sub(prev) == Some(2) && next.checked_sub(now) == Some(1)
                && self.source[j].seek_id == self.source[j + 1].seek_id
        };
        let mut chosen = Vec::with_capacity(rows.len());
        for (k, row) in rows.iter().enumerate() {
            let q = first + k;
            let j = self.indices[q];
            let reference = own[q].as_deref()?;
            let pick = picks[j].and_then(|(i, _)| {
                // After a seek the preceding drawing can lack a report. The
                // noise tolerance must not displace a strong picture match
                // already assigned to this same notification by the clock.
                let prior = row.frame_index;
                // A skipped notification can put the preceding picture just
                // inside this window. The original picture match can even
                // fall in the next window. In that case require the next
                // report to reject it by the same margin used in agrees().
                let skipped = !row.after_seek && q > 0 && q + 1 < own.len()
                    && self.skipped_before(j);
                let keep_change = skipped && row.captured && prior == i + 1
                    && recorded.get(prior).and_then(Option::as_deref).is_some_and(|candidate| {
                        let score = cosine_sim(reference, candidate);
                        let Some((owner, _)) = owners[prior] else { return false };
                        let rejected_by_next = owner == j + 1 && self.indices[q + 1] == owner
                            && self.source[j].seek_id == self.source[owner].seek_id
                            && self.drawn[prior] - self.drawn[i] < self.period
                            && own[q + 1].as_deref().is_some_and(|other|
                                score > cosine_sim(other, candidate) + DECIDE_MARGIN);
                        (owner == j || rejected_by_next) && score >= CLOCK_SIMILARITY
                            && recorded[i].as_deref().is_some_and(|image|
                                score - cosine_sim(reference, image) >= DECIDE_MARGIN)
                            && [q - 1, q + 1].iter().all(|&n| own[n].as_deref()
                                .is_some_and(|other| score - cosine_sim(other, candidate) >= DECIDE_MARGIN))
                    });
                let i = if keep_change || row.after_seek && row.captured && prior != i
                    && missed_predecessor(j)
                    && matches!(owners.get(prior), Some(Some((owner, _))) if *owner == j)
                    && (NOISY_SIMILARITY..ROW_SIMILARITY)
                        .contains(&cosine_sim(reference, recorded[i].as_deref()?))
                    && recorded[prior].as_deref().is_some_and(|image|
                        cosine_sim(reference, image) >= CLOCK_SIMILARITY)
                {
                    prior
                } else {
                    i
                };
                let image = recorded[i].as_deref()?;
                // A compressed seek landing is ambiguous when the next
                // notification shows the same drawing. The old time match
                // is not independent evidence that the landing was captured.
                if compressed_landing(row, q)
                    && own.get(q + 1).and_then(Option::as_deref)
                        .is_some_and(|next| cosine_sim(reference, next) >= SAME_PICTURE)
                    && !picks[j + 1].is_some_and(|(next, _)| {
                        next > i && recorded[next].as_deref().is_some_and(|other|
                            cosine_sim(reference, other) >= CLOCK_SIMILARITY)
                    })
                {
                    return None;
                }
                let score = cosine_sim(reference, image);
                ((score >= ROW_SIMILARITY && agrees(q, image, score))
                    || (score >= NOISY_SIMILARITY && agrees_within(NOISY_SPAN, q, image, score)))
                    .then_some(i)
            });
            chosen.push(pick);
        }
        // Two captures can be almost equally near a frame's time, and grain blurs the comparison
        // enough for the previous drawing to pass. When the browser showed a change but both rows
        // hold the same recorded picture, one is wrong: take another capture of that frame's own
        // interval, or call it missed.
        let same_capture = |a: usize, b: usize| {
            recorded[a].as_deref().zip(recorded[b].as_deref())
                .is_some_and(|(a, b)| cosine_sim(a, b) >= SAME_PICTURE)
        };
        let other_capture = |q: usize, wrong: usize| {
            let j = self.indices[q];
            let reference = own[q].as_deref()?;
            owners.iter().enumerate()
                .filter(|(i, owner)| {
                    owner.is_some_and(|(of, _)| of == j) && !same_capture(*i, wrong)
                })
                .filter_map(|(i, _)| {
                    let image = recorded[i].as_deref()?;
                    let score = cosine_sim(reference, image);
                    (score >= NOISY_SIMILARITY && agrees_within(NOISY_SPAN, q, image, score))
                        .then_some((i, score))
                })
                .max_by(|a, b| a.1.total_cmp(&b.1))
                .map(|(i, _)| i)
        };
        for k in 1..chosen.len() {
            let q = first + k;
            let (Some(p), Some(i)) = (chosen[k - 1], chosen[k]) else { continue };
            let (Some(before), Some(after)) = (own[q - 1].as_deref(), own[q].as_deref()) else { continue };
            if cosine_sim(before, after) >= CLEAR_CHANGE || !same_capture(p, i) {
                continue;
            }
            if let Some(later) = other_capture(q, p).filter(|&n| n > p) {
                chosen[k] = Some(later);
            } else if let Some(earlier) = other_capture(q - 1, i).filter(|&n| n < i) {
                chosen[k - 1] = Some(earlier);
            } else {
                let image = recorded[i].as_deref()?;
                let wrong = if cosine_sim(image, before) >= cosine_sim(image, after) { k } else { k - 1 };
                chosen[wrong] = None;
            }
        }
        // Never let a reversed estimate move playback backwards.
        let mut last = None;
        for pick in &mut chosen {
            if let Some(i) = *pick {
                if last.is_some_and(|prev| prev >= i) {
                    *pick = None;
                } else {
                    last = Some(i);
                }
            }
        }
        let accepted = chosen.iter().flatten().count();
        if accepted * 2 <= rows.len() {
            return None;
        }
        // A fast seek can compress several display times into one capture
        // interval. Retain a confirmed picture at a drawing change if it fits
        // between the timed picks, even when one neighbour repeats the drawing.
        let mut next = recorded.len();
        let mut prior: Vec<_> = chosen.iter().flatten().copied().collect();
        for (k, row) in rows.iter().enumerate().rev() {
            if let Some(i) = chosen[k] {
                prior.pop();
                next = i;
                continue;
            }
            let i = row.frame_index;
            let q = first + k;
            if !row.captured || i >= next || q == 0 || q + 1 == own.len() {
                continue;
            }
            let Some(image) = recorded[i].as_deref() else { continue };
            let score = cosine_sim(image, own[q].as_deref()?);
            // The initial match can already have the right picture when a
            // capture is late. A clock based on subtle changes may retain it
            // only in order, between two timed picks, within one period and
            // with no closer neighbouring reference.
            if report.subtle && score >= CLOCK_SIMILARITY && next < recorded.len()
                && prior.last().is_some_and(|&prev| prev < i)
                && !row.after_seek && !rows.get(k + 1).is_some_and(|r| r.after_seek)
                && (self.drawn[i] - self.source[self.indices[q]].display_at - delay).abs() < self.period
                && [q - 1, q + 1].iter().all(|&n| {
                    own[n].as_deref().is_some_and(|other| score >= cosine_sim(image, other))
                })
            {
                chosen[k] = Some(i);
                next = i;
                continue;
            }
            if score >= ROW_SIMILARITY
                && agrees(q, image, score)
                && [q - 1, q + 1].iter().any(|&neighbor| {
                    (neighbor == q + 1 || !compressed_landing(row, q))
                        && own[neighbor].as_deref().is_some_and(|other|
                            score - cosine_sim(image, other) >= DECIDE_MARGIN)
                })
                && prior.last().is_none_or(|&prev| prev < i)
            {
                chosen[k] = Some(i);
                next = i;
            }
        }
        // A late capture can be unused, or the only capture assigned to the
        // next report when that picture was lost. Require clock anchors on
        // both sides. Keep the original clock owners for diagnostics.
        for k in 1..chosen.len().saturating_sub(1) {
            if chosen[k].is_some() || rows[k].after_seek || rows[k + 1].after_seek {
                continue;
            }
            let (Some(left), Some(next)) = (chosen[k - 1], chosen[k + 1]) else { continue };
            let i = left + 1;
            let right = left + 2;
            let occupied = next == i;
            let end = k + 1 + usize::from(occupied);
            if chosen.get(end) != Some(&Some(right)) || rows[end].after_seek {
                continue;
            }
            let q = first + k;
            let j = self.indices[q];
            if self.indices[q - 1..=first + end].windows(2).any(|pair| pair[0] + 1 != pair[1])
                || (k - 1..=end).any(|r| picks[self.indices[first + r]].map(|p| p.0) != chosen[r])
            {
                continue;
            }
            let reports = &self.source[j - 1..=self.indices[first + end]];
            if !reports.windows(2).all(|pair| {
                pair[0].seek_id == pair[1].seek_id
                    && pair[0].presented_frames.zip(pair[1].presented_frames)
                        .is_some_and(|(a, b)| a.checked_add(1) == Some(b))
                    && ((pair[1].media_time - pair[0].media_time) * 1000.0 - self.period).abs() <= 1.0
            }) {
                continue;
            }
            let lateness = self.drawn[i] - self.source[j].display_at - delay;
            if lateness.abs() >= self.period {
                continue;
            }
            let reference = own[q].as_deref()?;
            if occupied {
                // Only move an existing match if the capture precedes its
                // expected time. Require all three picture errors to be
                // smaller than half the distance between the two alternatives.
                let separation = squared_distance(reference, own[q + 1].as_deref()?);
                if lateness < half || self.drawn[i] >= self.source[j + 1].display_at + delay {
                    continue;
                }
                // A weak clock must not transfer an existing, exclusive
                // assignment between indistinguishable source positions.
                let retain = report.subtle && separation == 0.0
                    && rows[k].captured && rows[k].frame_index == i
                    && !(rows[k + 1].captured && rows[k + 1].frame_index == i);
                if [(q - 1, left), (q, i), (q + 2, right)].iter().all(|&(r, c)| {
                    own[r].as_deref().zip(recorded[c].as_deref()).is_some_and(|(a, b)| {
                        cosine_sim(a, b) >= CLOCK_SIMILARITY
                            && (retain || 4.0 * squared_distance(a, b) < separation)
                    })
                }) {
                    chosen[k] = Some(i);
                    chosen[k + 1] = None;
                }
                continue;
            }
            // For an unused capture, check both changes even when a static
            // background dominates all three similarities.
            let Some(image) = recorded[i].as_deref() else { continue };
            let score = cosine_sim(reference, image);
            if score >= CLOCK_SIMILARITY
                && [(q - 1, left), (q + 1, right)].iter().all(|&(r, c)| {
                    own[r].as_deref().zip(recorded[c].as_deref()).is_some_and(|(other, captured)| {
                        score > cosine_sim(other, image)
                            && score > cosine_sim(reference, captured)
                            && changes_agree(reference, other, image, captured)
                    })
                })
            {
                chosen[k] = Some(i);
            }
        }
        let mut previous = chosen.iter().flatten().next().copied()?;
        let mut moved = 0;
        for (row, pick) in rows.iter_mut().zip(chosen) {
            let index = pick.unwrap_or(previous);
            moved += usize::from(row.frame_index != index || row.captured != pick.is_some());
            row.frame_index = index;
            row.captured = pick.is_some();
            previous = index;
        }
        // The initial time match trimmed the table using a different delay.
        // Only add an adjacent notification backed by the unused file edge.
        let begin = self.indices[first];
        let end = self.indices[first + rows.len() - 1];
        let edge = |j: usize, endpoint: usize, used: usize, edge_delay: f64| -> Option<StoredFrame> {
            let frame = self.source.get(j)?;
            let (candidate, _) = picks[j]?;
            let run = endpoint.min(candidate)..=endpoint.max(candidate);
            if run.contains(&used) {
                return None;
            }
            let thumb = normalize_pixels(&decode_thumb(frame.thumb.as_deref())?)?;
            // A single notification may cover multiple captures. Require the
            // same unique match under both clocks all the way to the file edge.
            for i in run {
                let (owner, distance) = owners[i]?;
                let edge_distance = (self.drawn[i] - (frame.display_at + edge_delay)).abs();
                if owner != j || edge_distance >= half || self.source.iter().enumerate().any(|(k, other)| {
                    k != j && ((self.drawn[i] - (other.display_at + delay)).abs() <= distance
                        || (self.drawn[i] - (other.display_at + edge_delay)).abs() <= edge_distance)
                }) {
                    return None;
                }
                let image = recorded[i].as_deref()?;
                if thumb.len() != image.len() || cosine_sim(&thumb, image) < CLOCK_SIMILARITY {
                    return None;
                }
            }
            let after_seek = j > 0 && super::frames::starts_segment(&self.source[j - 1], frame);
            if after_seek {
                if let Some(next) = self.source.get(j + 1) {
                    if next.display_at - frame.display_at < half {
                        let other = normalize_pixels(&decode_thumb(next.thumb.as_deref())?)?;
                        if other.len() != thumb.len() || cosine_sim(&thumb, &other) >= SAME_PICTURE {
                            return None;
                        }
                    }
                }
            }
            Some(StoredFrame {
                media_time: frame.media_time,
                frame_index: candidate,
                captured: true,
                verified: super::frames::FrameVerify::Unknown,
                misaligned: false,
                after_seek,
                paused: false,
                unconfirmed: false,
                presented_frames: frame.presented_frames,
                anime_gap_missing: None,
            })
        };
        if begin > 0 && rows[0].frame_index > 0 {
            if let Some(head) = edge(begin - 1, 0, rows[0].frame_index, report.edge_delays[0]) {
                rows.insert(0, head);
                report.recovered += 1;
            }
        }
        let last = recorded.len() - 1;
        if rows[rows.len() - 1].frame_index < last {
            if let Some(tail) = edge(end + 1, last, rows.last()?.frame_index, report.edge_delays[1]) {
                rows.push(tail);
                report.recovered += 1;
            }
        }
        report.capture_owners = owners.into_iter()
            .map(|owner| owner.and_then(|(j, _)| self.source[j].presented_frames))
            .collect();
        Some((moved, report))
    }

    // Time matching can put the last visible row just inside a recording
    // stall. A good thumbnail alone cannot distinguish it from the following
    // missed rows. Require a distinct recording for each row, with the same
    // local timing as the preceding, visually distinct drawing.
    fn recover_before_stall(
        &self,
        rows: &mut [StoredFrame],
        own: &[Option<Vec<f64>>],
        signatures: &[Vec<u8>],
    ) -> usize {
        let mut recovered = 0;
        for k in 1..rows.len() {
            if rows[k].captured || !rows[k - 1].captured {
                continue;
            }
            let last = rows[k].frame_index;
            if last + 1 >= self.drawn.len()
                || self.drawn[last + 1] - self.drawn[last] <= 2.0 * self.period
            {
                continue;
            }
            let mut base = k - 1;
            while base > 0 && rows[base].frame_index == last {
                base -= 1;
            }
            let first = rows[base].frame_index;
            if !rows[base].captured
                || last.checked_sub(first) != Some(k - base)
                || k - base > CANDIDATE_SPAN as usize + 1
            {
                continue;
            }
            let (Some(reference), Some(recorded), Some(target)) = (
                own[base].as_ref(),
                normalize_pixels(&signatures[first]),
                own[k].as_ref(),
            )
            else {
                continue;
            };
            let display = |j: usize| self.source[self.indices[j]].display_at;
            let delay = self.drawn[first] - display(base);
            let confirmed = (base + 1..=k).all(|j| {
                let i = first + (j - base);
                let prev = &rows[j - 1];
                let row = &rows[j];
                let consecutive = prev.presented_frames.zip(row.presented_frames)
                    .is_some_and(|(a, b)| a.checked_add(1) == Some(b));
                if row.after_seek
                    || !prev.captured
                    || !consecutive
                    || signatures_differ(&signatures[i], &signatures[last])
                    || ((row.media_time - prev.media_time) * 1000.0 - self.period).abs() > self.period * 0.1
                    || (display(j) - display(j - 1) - self.period).abs() >= self.period / 2.0
                    || (self.drawn[i] - display(j) - delay).abs() >= self.period / 2.0
                    || !self.allows(j, i)
                {
                    return false;
                }
                let (Some(thumb), Some(image)) =
                    (own[j].as_ref(), normalize_pixels(&signatures[i]))
                else {
                    return false;
                };
                let rival = cosine_sim(reference, &image).max(cosine_sim(thumb, &recorded));
                let score = cosine_sim(thumb, &image);
                let neighbors = &own[j.saturating_sub(CANDIDATE_SPAN as usize)
                    ..own.len().min(j + CANDIDATE_SPAN as usize + 1)];
                cosine_sim(thumb, target) >= SAME_PICTURE
                    && cosine_sim(reference, thumb) < SAME_PICTURE
                    && score > rival + DECIDE_MARGIN
                    && cosine_sim(reference, &recorded) > rival + DECIDE_MARGIN
                    && neighbors.iter().flatten().all(|other| {
                        cosine_sim(thumb, other) >= SAME_PICTURE
                            || score > cosine_sim(other, &image) + DECIDE_MARGIN
                    })
            });
            if confirmed {
                for (offset, row) in rows[base + 1..=k].iter_mut().enumerate() {
                    row.frame_index = first + 1 + offset;
                    row.captured = true;
                }
                recovered += k - base;
            }
        }
        recovered
    }

    // Two adjacent file indices can be hundreds of ms apart. Across a stall,
    // compare candidates to the actual display interval (including pauses).
    fn allows(&self, row: usize, candidate: usize) -> bool {
        let i = self.indices[row];
        let start = self.source[i].display_at + self.offset;
        let end = self.source.get(i + 1)
            .map_or(start + self.period, |next| next.display_at + self.offset);
        let t = self.drawn[candidate];
        if t >= start - self.period && t <= end + self.period {
            return true;
        }
        let anchor = self.drawn.partition_point(|&time| time < start);
        let lo = candidate.min(anchor.saturating_sub(1));
        let hi = candidate.max(anchor.min(self.drawn.len() - 1));
        !self.drawn[lo..=hi].windows(2).any(|w| w[1] - w[0] > 2.0 * self.period)
    }
}

pub(super) const CLOCK_SIMILARITY: f64 = 0.90;
/// Lower than `CLOCK_SIMILARITY`: here the time and the neighbouring frames already agree, and fine
/// patterns shrink differently in the browser and in the recording (0.87 on real YouTube anime).
/// Only a picture of something else must fail; the one real case scored 0.36.
const ROW_SIMILARITY: f64 = 0.70;
/// Grain and noise score lower still, even for the right picture. Below `ROW_SIMILARITY` a picture
/// counts only when none of this many frames on either side looks more like it.
const NOISY_SIMILARITY: f64 = 0.50;
const NOISY_SPAN: usize = 3;

fn refine_by_thumbnails_with_neighbors(
    matches: &[StoredFrame],
    thumbs: &[Option<&str>],
    signatures: &[Vec<u8>],
    leading_neighbors: &[Vec<f64>],
    trailing_neighbors: &[Vec<f64>],
    timing: Option<&CaptureTiming<'_>>,
) -> ThumbRefineResult {
    let sig_len = signatures.first().map(|s| s.len()).unwrap_or(0);
    let own: Vec<Option<Vec<f64>>> = thumbs
        .iter()
        .map(|b64| {
            let t = decode_thumb(*b64)?;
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
            if timing.is_some_and(|clock| !clock.allows(k, c)) {
                return f64::NEG_INFINITY;
            }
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

    if let Some(clock) = timing {
        moved += clock.recover_before_stall(&mut out, &own, signatures);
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

    let trimmed_front = matches.len() - out.len();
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

    let mut report = None;
    if let Some(clock) = timing {
        if let Some((changes, measurement)) = clock.select_by_clock(
            &mut out, &own, signatures, &mut sig_cache, trimmed_front,
        ) {
            moved += changes;
            report = Some(measurement);
        } else if out.windows(2).any(|w| w[0].frame_index == w[1].frame_index) {
            let display: Vec<_> = clock.indices[trimmed_front..trimmed_front + out.len()]
                .iter().map(|&i| clock.source[i].display_at).collect();
            super::held_frames::spread_with_timing(&mut out, signatures, clock.drawn, Some(&display));
        }
    }
    ThumbRefineResult {
        matches: out,
        moved,
        decided,
        clock: report,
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
fn align_whole_recording(
    rows: &[StoredFrame],
    source_indices: &[usize],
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
    let mut moved = 0usize;
    let mut matches: Vec<StoredFrame> = Vec::with_capacity(rows.len());
    for (row, k) in rows.iter().zip(source_indices) {
        let list = captures_of.get(k);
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

/// Without reference pictures only the clocks can tell which picture belongs to which frame.
/// Oversampled recordings stay with `align_whole_recording`: several pictures per frame have no
/// single delay.
fn match_by_display_clock(
    source: &[SourceFrame],
    drawn_at: &[f64],
    period_ms: f64,
) -> Option<(Vec<StoredFrame>, super::display_clock::DisplayClock)> {
    if period_ms >= median_interval(drawn_at, false) * MIN_OVERSAMPLE_RATIO_FOR_ALIGN {
        return None;
    }
    let frames = collapse_duplicate_reports(source);
    let clock = super::display_clock::measure(&frames, drawn_at, period_ms)?;
    let matches = super::display_clock::pick(&frames, drawn_at, period_ms, clock.delay_ms);
    (!matches.is_empty()).then_some((matches, clock))
}

pub enum RematchRefinement {
    Thumbnails { decided: usize, moved: usize, clock: Option<ClockReport> },
    WholeRecording { delay_ms: i64, moved: usize },
    DisplayClock(super::display_clock::DisplayClock),
}

/// True when nothing in the recording showed how late its pictures are: the browser sent no
/// reference pictures (DRM), and the clocks did not settle it either. The table then rests on an
/// assumed delay and may be off by whole frames. `align_whole_recording` does not count as settled:
/// on recordings with known answers and two pictures per frame, over half of its rows were wrong.
pub fn is_unconfirmed(source: &[SourceFrame], refined: Option<&RematchRefinement>) -> bool {
    if source.is_empty() || source.iter().any(|f| f.thumb.is_some()) {
        return false;
    }
    !matches!(refined, Some(RematchRefinement::DisplayClock(clock)) if clock.is_certain())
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
        let source = collapse_duplicate_reports(source);
        let thumbs: Vec<_> = rematched.source_indices.iter()
            .map(|&i| source[i].thumb.as_deref())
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
        let first = *rematched.source_indices.first()?;
        let end = rematched.source_indices.last()? + 1;
        let leading_neighbors: Vec<_> = source[first.saturating_sub(span)..first]
            .iter().filter_map(decode_norm).collect();
        let trailing_neighbors: Vec<_> = source[end..(end + span).min(source.len())]
            .iter().filter_map(decode_norm).collect();
        let r = refine_by_thumbnails_with_neighbors(
            &matches,
            &thumbs,
            signatures,
            &leading_neighbors,
            &trailing_neighbors,
            Some(&CaptureTiming {
                source: &source,
                indices: &rematched.source_indices,
                drawn: drawn_at,
                offset: rematched.offset_ms as f64,
                period: rematched.source_period_ms,
            }),
        );
        matches = r.matches;
        refined = Some(RematchRefinement::Thumbnails {
            decided: r.decided,
            moved: r.moved,
            clock: r.clock,
        });
    } else if let Some((picked, clock)) =
        match_by_display_clock(source, drawn_at, rematched.source_period_ms)
    {
        matches = picked;
        refined = Some(RematchRefinement::DisplayClock(clock));
    } else if let Some(r) = align_whole_recording(
        &matches,
        &rematched.source_indices,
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

    if !matches!(refined, Some(RematchRefinement::Thumbnails { .. } | RematchRefinement::DisplayClock(_)))
        && matches.windows(2).any(|w| w[0].frame_index == w[1].frame_index)
    {
        super::held_frames::spread_held_frames(&mut matches, signatures, drawn_at);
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

    // `blended` rows are recorded as a mix of the right picture and another one.
    fn rows_blended_with(
        blended: std::ops::Range<usize>,
        other: impl Fn(usize) -> u8,
        picture_percent: u16,
        range: std::ops::Range<f64>,
    ) -> Vec<StoredFrame> {
        let pictures: Vec<_> = (0..40).map(make_pattern).collect();
        let recorded: Vec<Vec<u8>> = pictures.iter().enumerate().map(|(k, picture)| {
            if !blended.contains(&k) {
                return picture.clone();
            }
            picture.iter().zip(&make_pattern(other(k)))
                .map(|(&p, &g)| ((u16::from(p) * picture_percent
                    + u16::from(g) * (100 - picture_percent)) / 100) as u8)
                .collect()
        }).collect();
        for k in blended {
            let score = cosine_sim(
                &normalize_pixels(&pictures[k]).unwrap(),
                &normalize_pixels(&recorded[k]).unwrap(),
            );
            assert!(range.contains(&score), "{k}: {score}");
        }
        let source: Vec<_> = pictures.iter().enumerate().map(|(k, image)| SourceFrame {
            media_time: k as f64 * 0.04,
            display_at: k as f64 * 40.0,
            presented_at: None,
            called_at: None,
            presented_frames: Some(k as i64 + 1),
            seek_id: None,
            thumb: Some(b64(image)),
        }).collect();
        let drawn: Vec<_> = (0..40).map(|k| k as f64 * 40.0 + 10.0).collect();
        let rows = rematch_from_pictures(&source, &drawn, &recorded, true).unwrap().matches;
        assert!(rows.iter().filter(|r| r.captured)
            .all(|r| r.frame_index as i64 + 1 == r.presented_frames.unwrap()));
        rows
    }

    fn rows_with_grain(picture_percent: u16, range: std::ops::Range<f64>) -> Vec<StoredFrame> {
        rows_blended_with(20..40, |_| 97, picture_percent, range)
    }

    #[test]
    fn a_coarsely_shrunk_picture_at_the_right_time_is_not_a_missed_frame() {
        let rows = rows_with_grain(60, ROW_SIMILARITY..CLOCK_SIMILARITY);
        assert!(rows.iter().all(|r| r.captured));
    }

    #[test]
    fn a_noisy_picture_counts_when_no_nearby_frame_looks_more_like_it() {
        let rows = rows_with_grain(45, NOISY_SIMILARITY..ROW_SIMILARITY);
        // The last frame may be left off the table, but no row may be a missed frame.
        assert!(rows.len() >= 39 && rows.iter().all(|r| r.captured));
    }

    #[test]
    fn a_noisy_picture_that_looks_more_like_a_nearby_frame_is_still_missed() {
        let rows = rows_blended_with(28..30, |k| k as u8 - 3, 45, NOISY_SIMILARITY..ROW_SIMILARITY);
        assert!(rows.iter().all(|r| r.captured != (29..31).contains(&r.presented_frames.unwrap())));
    }

    #[test]
    fn a_picture_of_something_else_is_still_a_missed_frame() {
        let rows = rows_with_grain(20, -1.0..NOISY_SIMILARITY);
        assert!(rows[21..].iter().all(|r| !r.captured));
    }

    #[test]
    fn weak_time_match_after_seek_preserves_the_stronger_picture_in_its_window() {
        assert_eq!(landing_index_with_missing_report(true), 9);
    }

    #[test]
    fn missing_next_report_does_not_promote_its_picture_to_the_landing() {
        assert_eq!(landing_index_with_missing_report(false), 8);
    }

    fn landing_index_with_missing_report(missing_before: bool) -> usize {
        let mut recorded: Vec<_> = (0..32).map(make_pattern).collect();
        let source: Vec<_> = recorded.iter().enumerate().map(|(k, image)| SourceFrame {
            media_time: k as f64 * 0.04 + if k >= 8 { 5.0 } else { 0.0 },
            display_at: k as f64 * 40.0,
            presented_at: None,
            called_at: None,
            presented_frames: Some(k as i64 + 1 + i64::from(k > 8 || (k == 8 && missing_before))),
            seek_id: Some(u64::from(k >= 8)),
            thumb: Some(b64(image)),
        }).collect();
        // Same two captures. If the next report is missing, the thumbnail
        // may already show that next picture when the landing is reported.
        let earlier: Vec<_> = recorded[8].iter().zip(make_pattern(97))
            .map(|(&p, g)| ((u16::from(p) * 45 + u16::from(g) * 55) / 100) as u8)
            .collect();
        let similarity = cosine_sim(
            &normalize_pixels(&recorded[8]).unwrap(), &normalize_pixels(&earlier).unwrap(),
        );
        assert!((NOISY_SIMILARITY..ROW_SIMILARITY).contains(&similarity));
        let mut drawn: Vec<_> = source.iter().map(|r| r.display_at + 8.0).collect();
        drawn.insert(9, drawn[8] + 10.0);
        recorded.insert(8, earlier);
        let result = rematch_from_pictures(&source, &drawn, &recorded, true).unwrap();
        let row = result.matches.iter().find(|r| r.after_seek).unwrap();
        assert!(row.captured);
        row.frame_index
    }

    #[test]
    fn missing_report_before_a_change_can_leave_two_candidates_in_the_same_window() {
        // Every other source position was reported. At the change, the
        // unreported picture is nearer the measured delay than the right one.
        let pictures: Vec<_> = (0..48).map(make_pattern).collect();
        let source: Vec<_> = pictures.iter().enumerate().map(|(k, picture)| SourceFrame {
            media_time: k as f64 / 30.0,
            display_at: k as f64 * 1000.0 / 30.0,
            presented_at: None,
            called_at: None,
            presented_frames: Some(k as i64 * 2 + 1),
            seek_id: Some(0),
            thumb: Some(b64(picture)),
        }).collect();
        let mut drawn: Vec<_> = source.iter().map(|s| s.display_at + 12.0).collect();
        drawn[16] += 8.0;
        drawn.insert(16, source[16].display_at + 6.0);
        let mut extra = pictures[16].clone();
        for pixel in &mut extra[..90] {
            *pixel = 255 - *pixel;
        }
        let mut recorded = pictures.clone();
        recorded.insert(16, extra);
        let result = rematch_from_pictures(&source, &drawn, &recorded, true).unwrap();
        let row = result.matches.iter().find(|r| r.presented_frames == Some(33)).unwrap();
        assert!(row.captured);
        assert_eq!(row.frame_index, 17);

        // The real change can fall in the next report's window. That
        // report rejects it because it matches this one more closely.
        drawn[17] = source[16].display_at + 34.0;
        let result = rematch_from_pictures(&source, &drawn, &recorded, true).unwrap();
        let row = result.matches.iter().find(|r| r.presented_frames == Some(33)).unwrap();
        assert!(row.captured);
        assert_eq!(row.frame_index, 17);
        assert_eq!(result.matches.iter().filter(|r| r.captured && r.frame_index == 17).count(), 1);
    }

    #[test]
    fn a_similar_previous_picture_must_not_replace_a_confirmed_change() {
        let mut pictures: Vec<_> = (0..32).map(make_pattern).collect();
        let mut changed = pictures[7].clone();
        for pixel in &mut changed[..36] {
            *pixel = 255 - *pixel;
        }
        pictures[8] = changed.clone();
        pictures[9] = changed;
        let own: Vec<_> = pictures.iter().map(|p| normalize_pixels(p)).collect();
        let similarity = cosine_sim(own[7].as_ref().unwrap(), own[8].as_ref().unwrap());
        assert!((CLOCK_SIMILARITY..1.0 - DECIDE_MARGIN).contains(&similarity));
        let source: Vec<_> = pictures.iter().enumerate().map(|(k, image)| SourceFrame {
            media_time: k as f64 * 0.04,
            display_at: k as f64 * 40.0,
            presented_at: None,
            called_at: None,
            presented_frames: Some(k as i64 + 1),
            seek_id: None,
            thumb: Some(b64(image)),
        }).collect();
        let mut drawn: Vec<_> = source.iter().map(|r| r.display_at + 6.0).collect();
        drawn[8] += 14.0;
        drawn.insert(8, source[8].display_at + 6.0);
        pictures.insert(8, pictures[7].clone());
        let indices: Vec<_> = (0..source.len()).collect();
        let clock = CaptureTiming {
            source: &source, indices: &indices, drawn: &drawn, offset: 22.0, period: 40.0,
        };
        let mut rows: Vec<_> = source.iter().enumerate().map(|(k, r)| StoredFrame {
            media_time: r.media_time,
            frame_index: k + usize::from(k >= 8),
            captured: true,
            verified: FrameVerify::Unknown,
            misaligned: false,
            after_seek: false,
            paused: false,
            unconfirmed: false,
            presented_frames: r.presented_frames,
            anime_gap_missing: None,
        }).collect();
        clock.select_by_clock(&mut rows, &own, &pictures, &mut HashMap::new(), 0).unwrap();
        assert!(rows[8].captured);
        assert_eq!(rows[8].frame_index, 9);
        assert_eq!(rows[9].frame_index, 10);
    }

    // Drawing 8 differs a little from drawing 7, and grain hides which of the two a capture shows.
    // Drawing 7 was captured once more, slightly nearer to frame 8's time than drawing 8 itself.
    fn rows_with_a_nearer_copy_of_the_previous_drawing(record_the_change: bool) -> Vec<StoredFrame> {
        let mut pictures: Vec<_> = (0..32).map(make_pattern).collect();
        let mut changed = pictures[7].clone();
        for pixel in &mut changed[..8] {
            *pixel = 255 - *pixel;
        }
        pictures[8] = changed;
        let grain = |picture: &[u8]| -> Vec<u8> {
            picture.iter().zip(&make_pattern(97))
                .map(|(&p, &g)| ((u16::from(p) * 60 + u16::from(g) * 40) / 100) as u8)
                .collect()
        };
        let source: Vec<_> = pictures.iter().enumerate().map(|(k, image)| SourceFrame {
            media_time: k as f64 * 0.04,
            display_at: k as f64 * 40.0,
            presented_at: None,
            called_at: None,
            presented_frames: Some(k as i64 + 1),
            seek_id: None,
            thumb: Some(b64(image)),
        }).collect();
        let mut recorded = pictures.clone();
        recorded[7] = grain(&pictures[7]);
        recorded[8] = grain(&pictures[if record_the_change { 8 } else { 7 }]);
        let norm = |p: &[u8]| normalize_pixels(p).unwrap();
        assert!(cosine_sim(&norm(&pictures[7]), &norm(&pictures[8])) < SAME_PICTURE);
        assert_eq!(cosine_sim(&norm(&recorded[7]), &norm(&recorded[8])) < SAME_PICTURE, record_the_change);
        let similarity = cosine_sim(&norm(&pictures[8]), &norm(&recorded[7]));
        assert!(similarity >= ROW_SIMILARITY
            && cosine_sim(&norm(&pictures[7]), &norm(&recorded[7])) <= similarity + DECIDE_MARGIN);
        let mut drawn: Vec<_> = source.iter().map(|r| r.display_at + 6.0).collect();
        drawn[8] += 10.0;
        drawn.insert(8, source[8].display_at + 6.0 - 9.0);
        recorded.insert(8, recorded[7].clone());
        rematch_from_pictures(&source, &drawn, &recorded, true).unwrap().matches
    }

    #[test]
    fn a_nearer_copy_of_the_previous_drawing_does_not_replace_the_change() {
        let rows = rows_with_a_nearer_copy_of_the_previous_drawing(true);
        let row = |n: i64| rows.iter().find(|r| r.presented_frames == Some(n)).unwrap();
        assert_eq!((row(8).captured, row(8).frame_index), (true, 7));
        assert_eq!((row(9).captured, row(9).frame_index), (true, 9));
        assert_eq!((row(10).captured, row(10).frame_index), (true, 10));
    }

    #[test]
    fn a_change_that_was_not_recorded_is_a_missed_frame() {
        let rows = rows_with_a_nearer_copy_of_the_previous_drawing(false);
        let missed: Vec<_> = rows.iter().filter(|r| !r.captured).map(|r| r.presented_frames.unwrap()).collect();
        assert_eq!(missed, [9]);
    }

    #[test]
    fn a_change_too_small_to_survive_recording_keeps_its_own_capture() {
        let mut pictures: Vec<_> = (0..32).map(make_pattern).collect();
        let shifted = |amount: u8| -> Vec<u8> {
            pictures[7].iter().enumerate()
                .map(|(i, &p)| if i % 2 == 0 { p.saturating_add(amount) } else { p.saturating_sub(amount) })
                .collect()
        };
        let (shown, captured) = (shifted(9), shifted(6));
        let similarity = |a: &[u8], b: &[u8]| {
            cosine_sim(&normalize_pixels(a).unwrap(), &normalize_pixels(b).unwrap())
        };
        assert!((CLEAR_CHANGE..SAME_PICTURE).contains(&similarity(&pictures[7], &shown)));
        assert!(similarity(&pictures[7], &captured) >= SAME_PICTURE);
        pictures[8] = shown;
        let source: Vec<_> = pictures.iter().enumerate().map(|(k, image)| SourceFrame {
            media_time: k as f64 * 0.04,
            display_at: k as f64 * 40.0,
            presented_at: None,
            called_at: None,
            presented_frames: Some(k as i64 + 1),
            seek_id: None,
            thumb: Some(b64(image)),
        }).collect();
        pictures[8] = captured;
        let drawn: Vec<_> = source.iter().map(|r| r.display_at + 6.0).collect();
        let rows = rematch_from_pictures(&source, &drawn, &pictures, true).unwrap().matches;
        assert!(rows.iter().all(|r| r.captured
            && r.frame_index as i64 + 1 == r.presented_frames.unwrap()));
    }

    #[test]
    fn small_transitions_can_establish_delay_but_periodic_ones_cannot() {
        for (periodic, partial) in [(false, false), (true, false), (false, true)] {
            let pictures: Vec<_> = (0..60).map(|k| {
                let mut picture = make_pattern(0);
                let start = if periodic { k % 2 } else if partial { k.min(30) } else { k };
                picture[start] = 255 - picture[start];
                picture[100 + start] = 255 - picture[100 + start];
                picture
            }).collect();
            let source: Vec<_> = pictures.iter().enumerate().map(|(k, image)| SourceFrame {
                media_time: k as f64 / 60.0,
                display_at: k as f64 * 1000.0 / 60.0,
                presented_at: None,
                called_at: None,
                presented_frames: Some(k as i64 + 1),
                seek_id: None,
                thumb: Some(b64(image)),
            }).collect();
            let drawn: Vec<_> = source.iter().map(|s| s.display_at + 12.0).collect();
            let result = rematch_from_pictures(&source, &drawn, &pictures, true).unwrap();
            let Some(RematchRefinement::Thumbnails { clock, .. }) = result.refined else { panic!() };
            if periodic || partial {
                assert!(clock.is_none());
            } else {
                assert!((clock.unwrap().delay_ms - 12.0).abs() < 0.01);
                assert_eq!(result.matches.len(), pictures.len());
                for (i, row) in result.matches.iter().enumerate() {
                    assert!(row.captured);
                    assert_eq!(row.frame_index, i);
                }
            }
        }
    }

    #[test]
    fn late_capture_with_a_small_change_survives_picture_matching() {
        // Strong changes establish the clock, then only a few pixels move.
        let mut pictures: Vec<_> = (0..32).map(make_pattern).collect();
        for (k, image) in pictures.iter_mut().enumerate().skip(8) {
            *image = make_pattern(0);
            image[k] = 255 - image[k];
        }
        let source: Vec<_> = pictures.iter().enumerate().map(|(k, image)| SourceFrame {
            media_time: k as f64 / 60.0,
            display_at: k as f64 * 1000.0 / 60.0,
            presented_at: None,
            called_at: None,
            presented_frames: Some(k as i64 + 1),
            seek_id: Some(0),
            thumb: Some(b64(image)),
        }).collect();
        // With just one capture between the two anchors, either the earlier
        // or the later source position can be missing at the very same time.
        for (missing, held) in [(None, false), (Some(12), false), (Some(13), false), (Some(12), true)] {
            let mut source = source.clone();
            if held {
                // Identical references cannot justify moving the clock match.
                source[12].thumb = source[13].thumb.clone();
            }
            let mut drawn: Vec<_> = source.iter().map(|r| r.display_at + 12.0).collect();
            drawn[12] += 10.0;
            let mut images = pictures.clone();
            if let Some(i) = missing {
                images.remove(i);
                drawn.remove(13);
            }
            let result = rematch_from_pictures(&source, &drawn, &images, true).unwrap();
            assert_eq!(result.matches.len(), source.len());
            for (k, row) in result.matches.iter().enumerate() {
                assert_eq!(row.captured, missing != Some(k), "row {k}, missing {missing:?}");
                assert_eq!(row.frame_index, k - usize::from(missing.is_some_and(|i| i <= k)));
            }
        }
    }

    #[test]
    fn isolated_miss_requires_a_unique_picture_between_confirmed_neighbours() {
        let images: Vec<_> = (0..32).map(make_pattern).collect();
        let source: Vec<_> = images.iter().enumerate().map(|(k, image)| SourceFrame {
            media_time: k as f64 * 0.04,
            display_at: k as f64 * 40.0,
            presented_at: None, called_at: None,
            presented_frames: Some(k as i64 + 1),
            seek_id: Some(0), thumb: Some(b64(image)),
        }).collect();
        let drawn: Vec<_> = source.iter().map(|r| r.display_at + 6.0).collect();
        let indices: Vec<_> = (0..32).collect();
        let original = match_frames_detailed(&source, &drawn, None).unwrap();
        for case in 0..6 {
            let mut src = source.clone();
            let mut times = drawn.clone();
            let mut pictures = images.clone();
            times[12] += 23.0;
            match case {
                0 => {}
                1 => pictures[12] = images[11].clone(),
                2 => src[12].thumb = src[11].thumb.clone(),
                3 => {
                    times.insert(13, times[12] + 2.0);
                    pictures.insert(13, images[12].clone());
                }
                4 => src[13].seek_id = Some(1),
                _ => src[12].presented_frames = None,
            }
            let own: Vec<_> = src.iter().map(|s| normalize_pixels(&decode_thumb(s.thumb.as_deref()).unwrap())).collect();
            let clock = CaptureTiming {
                source: &src, indices: &indices, drawn: &times, offset: 6.0, period: 40.0,
            };
            let mut rows = original.matches.clone();
            rows[12].captured = false;
            rows[12].frame_index = 11;
            clock.select_by_clock(&mut rows, &own, &pictures, &mut HashMap::new(), 0).unwrap();
            assert_eq!(rows[12].captured, case == 0, "case {case}");
            assert_eq!(rows[12].frame_index, if case == 0 { 12 } else { 11 });
        }
    }

    #[test]
    fn held_positions_follow_each_recordings_measured_delay() {
        let pictures: Vec<_> = (0..72).map(|k| make_pattern(k / 6)).collect();
        let source: Vec<_> = pictures.iter().enumerate().map(|(k, image)| SourceFrame {
            media_time: k as f64 * 0.04,
            display_at: k as f64 * 40.0,
            presented_at: None,
            called_at: None,
            presented_frames: Some(k as i64 + 1),
            seek_id: None,
            thumb: Some(b64(image)),
        }).collect();
        for delay in [4.0, 34.0, 54.0] {
            let drawn: Vec<_> = source.iter().map(|r| r.display_at + delay).collect();
            let result = rematch_from_pictures(&source, &drawn, &pictures, true).unwrap();
            assert_eq!(result.matches.len(), source.len(), "delay {delay}");
            for row in result.matches {
                let index = row.presented_frames.unwrap() as usize - 1;
                assert!(row.captured, "missing {index} at delay {delay}");
                assert_eq!(row.frame_index, index, "delay {delay}");
            }
        }
    }

    #[test]
    fn edges_require_unique_timing_and_matching_thumbnails() {
        let pictures: Vec<_> = (0..32).map(make_pattern).collect();
        let source: Vec<_> = pictures.iter().enumerate().map(|(k, image)| SourceFrame {
            media_time: k as f64 * 0.04,
            display_at: k as f64 * 40.0,
            presented_at: None,
            called_at: None,
            presented_frames: Some(k as i64 + 1),
            seek_id: Some(0),
            thumb: Some(b64(image)),
        }).collect();
        let drawn: Vec<_> = source.iter().map(|r| r.display_at + 6.0).collect();
        let own: Vec<_> = pictures[1..31].iter().map(|p| normalize_pixels(p)).collect();
        let indices: Vec<_> = (1..31).collect();
        let original = match_frames_detailed(&source, &drawn, None).unwrap();
        for case in 0..8 {
            let mut src = source.clone();
            let mut times = drawn.clone();
            let mut captured = pictures.clone();
            match case {
                1 => src[31].thumb = src[25].thumb.clone(),
                2 => {
                    let mut rival = src[31].clone();
                    rival.presented_frames = Some(33);
                    src.push(rival);
                }
                3 => {
                    src[31].seek_id = Some(1);
                    let mut next = src[31].clone();
                    next.display_at += 10.0;
                    next.presented_frames = Some(33);
                    src.push(next);
                }
                4 => {
                    // Capture stopped one frame early after a 40 ms delay
                    // increase. The last two notifications show the same image.
                    src[31].thumb = src[30].thumb.clone();
                    times.pop();
                    captured.pop();
                    for t in &mut times[24..] {
                        *t += 40.0;
                    }
                }
                5 | 6 => {
                    // Two captures for the last notification. A conflicting
                    // picture between the best capture and the end must veto it.
                    times.extend([drawn[31] + 5.0, drawn[31] + 10.0]);
                    captured.push(pictures[if case == 5 { 31 } else { 25 }].clone());
                    captured.push(pictures[31].clone());
                }
                7 => {
                    times.insert(0, drawn[0] - 5.0);
                    captured.insert(0, pictures[0].clone());
                }
                _ => {}
            }
            let clock = CaptureTiming {
                source: &src, indices: &indices, drawn: &times, offset: 22.0, period: 40.0,
            };
            let mut rows: Vec<_> = indices.iter().map(|&k| {
                let mut row = original.matches[0].clone();
                row.media_time = src[k].media_time;
                row.frame_index = k + usize::from(case == 7);
                row.presented_frames = src[k].presented_frames;
                row
            }).collect();
            let (_, report) = clock.select_by_clock(
                &mut rows, &own, &captured, &mut HashMap::new(), 0,
            ).unwrap();
            let both = matches!(case, 0 | 5 | 7);
            assert_eq!(report.recovered, if both { 2 } else { 1 }, "case {case}");
            assert_eq!(rows[0].presented_frames, Some(1));
            assert_eq!(rows.last().unwrap().presented_frames, Some(if both { 32 } else { 31 }));
            if both {
                assert_eq!(rows[0].frame_index, usize::from(case == 7));
                assert_eq!(rows.last().unwrap().frame_index, 31 + usize::from(case == 7));
            }
        }
    }

    #[test]
    fn an_unreported_picture_must_not_set_the_clock_one_tick_early() {
        // Each pair of reports spans two source ticks. Some intermediate
        // pictures resemble the upcoming drawing, the others the previous one.
        let images: Vec<_> = (0..24).map(make_pattern).collect();
        let own: Vec<_> = images.iter().map(|p| normalize_pixels(p)).collect();
        let source: Vec<_> = (0..24).map(|k| SourceFrame {
            media_time: k as f64 * 0.04,
            display_at: k as f64 * 40.0,
            presented_at: None,
            called_at: None,
            presented_frames: Some(2 * k + 1),
            seek_id: None,
            thumb: None,
        }).collect();
        let mut recorded = vec![own[0].clone()];
        for k in 1..images.len() {
            let mut between = images[if k % 3 == 0 { k - 1 } else { k }].clone();
            for pixel in &mut between[..24] {
                *pixel = 255 - *pixel;
            }
            recorded.push(normalize_pixels(&between));
            recorded.push(own[k].clone());
        }
        let drawn: Vec<_> = (0..recorded.len()).map(|k| 18.0 + k as f64 * 20.0).collect();
        let indices: Vec<_> = (0..images.len()).collect();
        let clock = CaptureTiming {
            source: &source, indices: &indices, drawn: &drawn, offset: 0.0, period: 40.0,
        };
        assert_eq!(clock.measured_delay(&own, &recorded).unwrap().delay_ms, 18.0);
    }

    #[test]
    fn drift_requires_two_consecutive_shifts_in_the_same_direction() {
        assert_eq!(section_drift(&[32.0], 5.0, 30.0), None);
        assert_eq!(section_drift(&[20.0, -10.0], 5.0, 30.0), Some(false));
        assert_eq!(section_drift(&[20.0, 5.0, 20.0], 5.0, 30.0), Some(false));
        assert_eq!(section_drift(&[15.0, 16.0], 5.0, 30.0), Some(true));
        assert_eq!(section_drift(&[-6.0, -7.0], 5.0, 30.0), Some(true));
        assert_eq!(section_drift(&[15.0, 16.0], 5.0, 60.0), Some(false));
    }

    #[test]
    fn delay_report_shows_a_late_change_without_changing_the_median() {
        let source: Vec<_> = (0..50).map(|k| SourceFrame {
            media_time: k as f64 * 0.04,
            display_at: k as f64 * 40.0,
            presented_at: None,
            called_at: None,
            presented_frames: Some(k + 1),
            seek_id: None,
            thumb: None,
        }).collect();
        let drawn: Vec<_> = source.iter().enumerate().map(|(k, r)| {
            r.display_at + if k < 40 { 5.0 } else { 25.0 }
        }).collect();
        let images: Vec<_> = (0..50).map(|k| normalize_pixels(&make_pattern(k))).collect();
        let indices: Vec<_> = (0..50).collect();
        let clock = CaptureTiming {
            source: &source, indices: &indices, drawn: &drawn, offset: 22.0, period: 40.0,
        };
        let report = clock.measured_delay(&images, &images).unwrap();
        assert_eq!(report.delay_ms, 5.0);
        assert_eq!(report.drift, [Some(false), Some(false), Some(false), Some(false), Some(true)]);
        assert_eq!(report.sections, [Some(5.0), Some(5.0), Some(5.0), Some(5.0), Some(25.0)]);
    }

    #[test]
    fn a_single_drawing_cannot_establish_a_delay() {
        let own = vec![normalize_pixels(&make_pattern(1)); 8];
        let clock = CaptureTiming {
            source: &[], indices: &[], drawn: &[], offset: 22.0, period: 40.0,
        };
        assert!(clock.measured_delay(&own, &own).is_none());
    }

    #[test]
    fn skipped_report_at_seek_can_hide_an_earlier_frame_of_the_same_drawing() {
        let pictures: Vec<_> = (0..48).map(|k| make_pattern(k / 2)).collect();
        let source: Vec<_> = pictures.iter().enumerate().map(|(k, image)| SourceFrame {
            media_time: k as f64 * 0.04 + if k >= 24 { 10.0 } else { 0.0 },
            display_at: k as f64 * 40.0 - if k > 24 { 69.0 } else if k == 24 { 39.0 } else { 0.0 },
            presented_at: None,
            called_at: None,
            presented_frames: Some(k as i64 + 1 + i64::from(k >= 24)),
            seek_id: Some(u64::from(k >= 24)),
            thumb: Some(b64(image)),
        }).collect();
        for delay in [4.0, 34.0] {
            let mut drawn: Vec<_> = source.iter().map(|r| r.display_at + delay).collect();
            // The first capture after the seek is from the skipped report.
            // Its picture also matches both following frames of the held drawing.
            drawn.remove(24);
            let mut captured = pictures.clone();
            captured.remove(23);
            let result = rematch_from_pictures(&source, &drawn, &captured, true).unwrap();
            let seek = result.matches.iter().position(|r| r.after_seek).unwrap();
            assert!(!result.matches[seek - 1].captured);
            assert!(!result.matches[seek].captured);
            assert!(result.matches[seek + 1].captured);
            assert_eq!(result.matches[seek + 1].frame_index, 24);
        }
    }

    #[test]
    fn missing_seek_landing_is_not_proven_by_the_next_identical_picture() {
        let pictures: Vec<_> = (0..48).map(|k| make_pattern(k / 2)).collect();
        let source: Vec<_> = pictures.iter().enumerate().map(|(k, image)| SourceFrame {
            media_time: k as f64 * 0.04 + if k >= 24 { 10.0 } else { 0.0 },
            display_at: k as f64 * 40.0 - if k > 24 { 30.0 } else { 0.0 },
            presented_at: None,
            called_at: None,
            presented_frames: Some(k as i64 + 1),
            seek_id: Some(u64::from(k >= 24)),
            thumb: Some(b64(image)),
        }).collect();
        let mut captured = pictures.clone();
        captured.remove(24);
        for delay in [4.0, 34.0] {
            let mut drawn: Vec<_> = source.iter().map(|r| r.display_at + delay).collect();
            drawn.remove(24);
            let result = rematch_from_pictures(&source, &drawn, &captured, true).unwrap();
            let seek = result.matches.iter().position(|r| r.after_seek).unwrap();
            assert!(!result.matches[seek].captured);
            assert!(result.matches[seek + 1].captured);
            assert_eq!(result.matches[seek + 1].frame_index, 24);
        }
    }

    #[test]
    fn last_recording_before_stall_needs_independent_timing_and_picture_evidence() {
        let sig = vec![make_pattern(1), make_pattern(2), make_pattern(2), make_pattern(3)];
        let source: Vec<_> = (0..5).map(|i| SourceFrame {
            media_time: i as f64 * 0.04,
            display_at: i as f64 * 40.0,
            presented_at: None,
            called_at: None,
            presented_frames: Some(i + 1),
            seek_id: None,
            thumb: None,
        }).collect();
        let initial = crate::video::frames::decode_frames(
            "[[0,0,1,0,0,1],[0.04,2,1,0,0,2],[0.08,2,0,0,0,3],[0.12,2,0,0,0,4],[0.16,2,0,0,0,5]]"
        ).unwrap();
        for case in 0..8 {
            let mut rows = initial.clone();
            let mut own: Vec<_> = [0, 1, 1, 1, 3].iter().map(|&i| normalize_pixels(&sig[i])).collect();
            let mut drawn = [5.0, 45.0, 85.0, 330.0];
            let mut recorded = sig.clone();
            match case {
                1 => rows[2].after_seek = true,
                2 => rows[1].presented_frames = None,
                3 => drawn[2] = 59.0,
                4 => drawn[3] = 125.0,
                5 => own[2] = None,
                6 => recorded[1] = make_pattern(3),
                7 => recorded[1..3].fill(make_pattern(3)),
                _ => {}
            }
            let timing = CaptureTiming {
                source: &source, indices: &[0, 1, 2, 3, 4], drawn: &drawn,
                offset: 30.0, period: 40.0,
            };
            let moved = timing.recover_before_stall(&mut rows, &own, &recorded);
            if case == 0 {
                assert_eq!(moved, 2);
                assert_eq!(rows[1].frame_index, 1);
                assert_eq!(rows[2].frame_index, 2);
                assert!(rows[2].captured);
                // Same drawing continues during the stall, without another recording.
                assert!(!rows[3].captured);
            } else {
                assert_eq!(moved, 0, "case {case}");
                assert!(!rows[2].captured);
                assert_eq!(rows[1].frame_index, 2);
            }
        }
    }

    #[test]
    fn thumbnail_match_after_a_stall_cannot_hide_a_missed_frame() {
        // Row 2 has a perfect visual match at the next file index, but that
        // image was recorded much later. A real pause extends the interval.
        let sig = vec![make_pattern(1), make_pattern(2), make_pattern(3)];
        let mut source: Vec<_> = (0..4).map(|i| SourceFrame {
            media_time: i as f64 * 0.04,
            display_at: i as f64 * 40.0,
            presented_at: None,
            called_at: None,
            presented_frames: Some(i + 1),
            seek_id: None,
            thumb: None,
        }).collect();
        let rows = crate::video::frames::decode_frames(
            "[[0,0,1],[0.04,0,0],[0.08,2,1]]"
        ).unwrap();
        let images: Vec<_> = sig.iter().map(|s| b64(s)).collect();
        let thumbs: Vec<_> = images.iter().map(|s| Some(s.as_str())).collect();
        for (next, expected) in [(80.0, false), (840.0, true)] {
            source[2].display_at = next;
            source[3].display_at = next + 40.0;
            let timing = CaptureTiming {
                source: &source, indices: &[0, 1, 2], drawn: &[30.0, 810.0, 870.0],
                offset: 30.0, period: 40.0,
            };
            let result = refine_by_thumbnails_with_neighbors(
                &rows, &thumbs, &sig, &[], &[], Some(&timing),
            );
            assert_eq!(result.matches[1].captured, expected);
            assert_eq!(result.matches[1].frame_index, usize::from(expected));
        }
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
                after_seek: false,
                paused: false,
                unconfirmed: false,
                presented_frames: None,
                anime_gap_missing: None,
            },
            StoredFrame {
                media_time: 1.0,
                frame_index: 0,
                captured: true,
                verified: FrameVerify::Unknown,
                misaligned: false,
                after_seek: false,
                paused: false,
                unconfirmed: false,
                presented_frames: None,
                anime_gap_missing: None,
            },
            StoredFrame {
                media_time: 2.0,
                frame_index: 3,
                captured: true,
                verified: FrameVerify::Unknown,
                misaligned: false,
                after_seek: false,
                paused: false,
                unconfirmed: false,
                presented_frames: None,
                anime_gap_missing: None,
            },
            StoredFrame {
                media_time: 3.0,
                frame_index: 3,
                captured: true,
                verified: FrameVerify::Unknown,
                misaligned: false,
                after_seek: false,
                paused: false,
                unconfirmed: false,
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
    fn replaying_the_same_media_times_keeps_both_passes_in_order() {
        // Two passes through 24 source frames, sampled twice per frame.
        let source: Vec<_> = (0..48).map(|k| SourceFrame {
            media_time: (k % 24) as f64 / 24.0,
            display_at: 1000.0 + k as f64 * 1000.0 / 24.0,
            presented_at: None,
            called_at: None,
            presented_frames: Some(k + 1),
            seek_id: None,
            thumb: Some(b64(&make_pattern((k % 24) as u8))),
        }).collect();
        let drawn: Vec<_> = (0..96).map(|k| 1022.0 + k as f64 * 1000.0 / 48.0).collect();
        let pictures: Vec<_> = (0..96).map(|k| make_pattern((k / 2 % 24) as u8)).collect();
        for thumbs in [false, true] {
            let result = rematch_from_pictures(&source, &drawn, &pictures, thumbs).unwrap();
            assert!(result.refined.is_some());
            assert_eq!(result.matches.len(), 48);
            assert!(result.matches[24].after_seek);
            for (k, row) in result.matches.iter().enumerate() {
                assert_eq!(row.frame_index / 2, k, "thumbs={thumbs}");
            }
        }
    }

    #[test]
    fn only_recordings_without_reference_pictures_and_without_a_settled_delay_are_unconfirmed() {
        let recorded = |count: usize, jitter: [f64; 3], thumb: bool| {
            let shown = |k: usize| 1000.0 + k as f64 * 1000.0 / 24.0 + jitter[k % 3]
                + if jitter[1] == 0.0 { 0.0 } else { ((k * k * 7) % 11) as f64 * 0.4 };
            let source: Vec<SourceFrame> = (0..count).map(|k| SourceFrame {
                media_time: k as f64 / 24.0,
                display_at: shown(k),
                presented_at: None,
                called_at: None,
                seek_id: None,
                presented_frames: Some(k as i64),
                thumb: thumb.then(|| b64(&make_pattern((k % 24) as u8))),
            }).collect();
            let drawn: Vec<f64> = (0..count).map(|k| shown(k) + 9.0).collect();
            let pictures: Vec<_> = (0..count).map(|k| make_pattern((k % 24) as u8)).collect();
            let result = rematch_from_pictures(&source, &drawn, &pictures, true);
            is_unconfirmed(&source, result.as_ref().and_then(|r| r.refined.as_ref()))
        };
        let uneven = [0.0, 4.0, -3.0];
        assert!(!recorded(96, uneven, false), "delay measured");
        assert!(recorded(96, [0.0; 3], false), "even pace: whole frames unknown");
        assert!(recorded(10, uneven, false), "too short to measure");
        let aligned = RematchRefinement::WholeRecording { delay_ms: 22, moved: 0 };
        assert!(is_unconfirmed(
            &[SourceFrame { media_time: 0.0, display_at: 0.0, presented_at: None, called_at: None, seek_id: None, presented_frames: None, thumb: None }],
            Some(&aligned),
        ));
        assert!(!recorded(96, [0.0; 3], true), "reference pictures decide");
        assert!(!is_unconfirmed(&[], None), "clip without reports has no table to doubt");
    }

    #[test]
    fn align_whole_recording_skips_60fps_sources() {
        let period_ms = 1000.0 / 59.94;
        let source: Vec<SourceFrame> = (0..10)
            .map(|k| SourceFrame {
                media_time: (k as f64) * period_ms / 1000.0,
                display_at: 1000.0 + (k as f64) * period_ms,
                presented_at: None,
                called_at: None,
                seek_id: None,
                presented_frames: Some(k as i64),
                thumb: None,
            })
            .collect();
        let drawn_at: Vec<f64> = (0..10).map(|i| 1000.0 + (i as f64) * 19.0).collect();
        let changed = vec![true; 10];
        let rows = match_frames_detailed(&source, &drawn_at, Some(&changed))
            .unwrap();
        assert!(
            align_whole_recording(&rows.matches, &rows.source_indices, &source, &drawn_at, &changed, (0, 20), period_ms).is_none()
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
                presented_at: None,
                called_at: None,
                seek_id: None,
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
            !matches!(res.refined, Some(RematchRefinement::WholeRecording { .. })),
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
                after_seek: false,
                paused: false,
                unconfirmed: false,
                presented_frames: Some(i as i64),
                anime_gap_missing: None,
            })
            .collect();

        let trailing = vec![normalize_pixels(&p4).unwrap()];
        let ordered: Vec<_> = initial.iter().map(|m| thumbs.get(&m.media_time.to_bits()).map(String::as_str)).collect();
        let res = refine_by_thumbnails_with_neighbors(&initial, &ordered, &signatures, &[], &trailing, None);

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
