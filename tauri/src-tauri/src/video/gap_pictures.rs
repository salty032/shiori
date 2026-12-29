//! Give a source frame the browser never reported its own picture back, when the recording has it.
//! Rows are added only for pictures that were recorded; a frame is never made up from timing alone.
use super::frames::{median_interval, FrameVerify, SourceFrame, StoredFrame};
use super::rematch::{
    cosine_sim, decode_thumb, normalize_pixels, CLOCK_SIMILARITY, DECIDE_MARGIN, SAME_PICTURE,
};

// Sparse notifications can make the usual interval twice the source period.
// Never infer a picture from that period alone: a shifted pair of endpoints
// would put a real picture on the wrong source tick.
fn confirmed_middle(
    source: &[SourceFrame], drawn: &[f64], pictures: &[Vec<u8>],
    a: &StoredFrame, b: &StoredFrame,
) -> bool {
    let (left, right) = (a.frame_index, b.frame_index);
    if right.checked_sub(left) != Some(2) || drawn.len() != pictures.len() || right >= drawn.len() {
        return false;
    }
    let tick = (b.media_time - a.media_time) * 500.0;
    let times = &drawn[left..=right];
    if !times.windows(2).all(|w| (w[1] - w[0] - tick).abs() < tick / 2.0)
        || (times[2] - times[0] - 2.0 * tick).abs() >= tick / 2.0
    {
        return false;
    }
    let Ok(i) = source.binary_search_by(|f| f.media_time.total_cmp(&a.media_time)) else {
        return false;
    };
    let Some(next) = source.get(i + 1) else { return false };
    if next.media_time != b.media_time || next.seek_id != source[i].seek_id {
        return false;
    }
    let Some(middle) = normalize_pixels(&pictures[left + 1]) else { return false };
    [(left, &source[i]), (right, next)].iter().all(|&(index, frame)| {
        let thumb = decode_thumb(frame.thumb.as_deref()).and_then(|v| normalize_pixels(&v));
        let Some(reference) = thumb else { return false };
        let Some(image) = normalize_pixels(&pictures[index]) else { return false };
        if image.len() != reference.len() || middle.len() != image.len() {
            return false;
        }
        let score = cosine_sim(&reference, &image);
        score >= CLOCK_SIMILARITY && score - cosine_sim(&reference, &middle) >= DECIDE_MARGIN
    })
}


/// Adds a row for each single unreported frame whose picture is unmistakable: both neighbours are
/// captured, and exactly one picture unlike either of them was recorded in between. A held drawing
/// looks the same as a missed capture, so those gaps stay gaps. Returns the number of added rows.
fn recover_pictures(
    rows: &mut Vec<StoredFrame>, signatures: &[Vec<u8>], source: &[SourceFrame], drawn: &[f64],
) -> usize {
    let times: Vec<f64> = rows.iter().map(|r| r.media_time).collect();
    let period = median_interval(&times, true);
    if !(period > 0.0) {
        return 0;
    }
    let source_period = super::frames::table_period_ms(&times, rows).map(|ms| ms / 1000.0);
    // Only a single increasing timeline can identify the two source
    // thumbnails by media time. Require all reports to fit the finer grid.
    let sparse_tick = source_period.filter(|&tick| {
        period >= 1.5 * tick && source.len() >= 20
            && source.windows(2).all(|p| p[0].media_time < p[1].media_time && p[0].seek_id == p[1].seek_id)
            && source.iter().all(|frame| {
                let elapsed = frame.media_time - source[0].media_time;
                (elapsed - (elapsed / tick).round() * tick).abs() <= 0.0015
            })
    });
    let mut found = Vec::new();
    for (k, pair) in rows.windows(2).enumerate() {
        let (a, b) = (&pair[0], &pair[1]);
        let usable = |r: &StoredFrame| r.captured && !r.misaligned && !r.unconfirmed;
        if !usable(a) || !usable(b) || b.after_seek {
            continue;
        }
        let (Some(from), Some(to)) = (a.presented_frames, b.presented_frames) else { continue };
        // A missing presentation report does not imply a single missing source
        // position. Rounding 50 ms / 33 ms to two would put the midpoint
        // between ticks of a 60 fps source. With millisecond timestamps a
        // single interval and half a double interval can differ by up to 1 ms.
        let gap = b.media_time - a.media_time;
        let double = |tick: f64| (gap / tick).round() == 2.0
            && (gap / 2.0 - tick).abs() <= 0.001 + 1e-9;
        if to.checked_sub(from) != Some(2)
            || source_period.is_some_and(|tick| (gap / tick).round() > 2.0)
            || (!double(period) && !(sparse_tick.is_some_and(double)
                && confirmed_middle(source, drawn, signatures, a, b)))
        {
            continue;
        }
        if let Some(index) = only_picture_between(signatures, a.frame_index, b.frame_index) {
            found.push((
                k + 1,
                StoredFrame {
                    media_time: (a.media_time + b.media_time) / 2.0,
                    frame_index: index,
                    captured: true,
                    verified: FrameVerify::Unknown,
                    misaligned: false,
                    after_seek: false,
                    paused: false,
                    unconfirmed: false,
                    presented_frames: Some(from + 1),
                    anime_gap_missing: None,
                },
            ));
        }
    }
    let added = found.len();
    for (at, row) in found.into_iter().rev() {
        rows.insert(at, row);
    }
    added
}

fn only_picture_between(signatures: &[Vec<u8>], left: usize, right: usize) -> Option<usize> {
    if right <= left + 1 || right >= signatures.len() {
        return None;
    }
    let before = normalize_pixels(&signatures[left])?;
    let after = normalize_pixels(&signatures[right])?;
    let mut first: Option<(usize, Vec<f64>)> = None;
    for (i, pixels) in signatures.iter().enumerate().take(right).skip(left + 1) {
        let picture = normalize_pixels(pixels)?;
        if cosine_sim(&picture, &before) >= SAME_PICTURE || cosine_sim(&picture, &after) >= SAME_PICTURE {
            continue;
        }
        match &first {
            None => first = Some((i, picture)),
            Some((_, seen)) if cosine_sim(seen, &picture) >= SAME_PICTURE => {}
            Some(_) => return None,
        }
    }
    first.map(|(i, _)| i)
}

pub(super) fn finish_picture_matching(
    rows: &mut Vec<StoredFrame>,
    pictures: &[Vec<u8>],
    owners: &[Option<i64>],
    source: &[SourceFrame],
    drawn: &[f64],
) -> usize {
    let recovered = recover_pictures(rows, pictures, source, drawn);
    restore_held_positions(rows, pictures, owners);
    recovered
}

/// Correct only the position within a held drawing. Run after gap recovery:
/// an apparently free capture may belong to a newly recovered row.
fn restore_held_positions(
    rows: &mut [StoredFrame],
    pictures: &[Vec<u8>],
    owners: &[Option<i64>],
) {
    if owners.is_empty() || owners.len() != pictures.len() {
        return;
    }
    // Decide from the original table so one correction cannot justify another.
    let changes: Vec<_> = rows.windows(5).enumerate().filter_map(|(start, window)| {
        let [a, b, row, c, d] = window else { return None };
        if window.iter().any(|r| !r.captured || r.misaligned || r.unconfirmed) {
            return None;
        }
        // On both sides the browser counter and capture index must advance
        // together. Media time alone is not monotonic across a seek.
        let offset = |r: &StoredFrame| Some(i128::from(r.presented_frames?) - r.frame_index as i128);
        let base = offset(b)?;
        if offset(a)? != base || offset(c)? != base || offset(d)? != base {
            return None;
        }
        let id = row.presented_frames?;
        let target = usize::try_from(i128::from(id) - base).ok()?;
        let current = row.frame_index;
        if current == target || b.frame_index >= current.min(target)
            || c.frame_index <= current.max(target)
            || owners.get(current)? != &Some(id) || owners.get(target)? != &Some(id)
        {
            return None;
        }
        let old = normalize_pixels(&pictures[current])?;
        let new = normalize_pixels(&pictures[target])?;
        (cosine_sim(&old, &new) >= SAME_PICTURE).then_some((start + 2, target))
    }).collect();
    for (index, target) in changes {
        rows[index].frame_index = target;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn recover_unreported_frames(rows: &mut Vec<StoredFrame>, signatures: &[Vec<u8>]) -> usize {
        recover_pictures(rows, signatures, &[], &[])
    }

    fn picture(seed: usize) -> Vec<u8> {
        (0..1024).map(|i| (((i * (seed * 13 + 7)) ^ (seed * 53)) % 256) as u8).collect()
    }

    // Eight source frames at 30fps with the report for frame 3 missing.
    fn rows(file_index: impl Fn(usize) -> usize) -> Vec<StoredFrame> {
        (0..8)
            .filter(|&n| n != 3)
            .map(|n| StoredFrame {
                media_time: n as f64 / 30.0,
                frame_index: file_index(n),
                captured: true,
                verified: FrameVerify::Unknown,
                misaligned: false,
                after_seek: false,
                paused: false,
                unconfirmed: false,
                presented_frames: Some(100 + n as i64),
                anime_gap_missing: None,
            })
            .collect()
    }

    fn pictures(seeds: &[usize]) -> Vec<Vec<u8>> {
        seeds.iter().map(|&s| picture(s)).collect()
    }

    #[test]
    fn held_position_follows_the_counter_even_when_media_time_rewinds() {
        let mut table = rows(|n| if n == 4 { 3 } else { n });
        table[3].after_seek = true;
        table[3].media_time = 0.0;
        let images = pictures(&[1, 2, 3, 4, 4, 5, 6, 7]);
        let owners = [None, None, None, Some(104), Some(104), None, None, None];
        restore_held_positions(&mut table, &images, &owners);
        assert_eq!(table[3].frame_index, 4);
    }

    #[test]
    fn held_position_needs_both_outer_rows_and_the_same_clock_owner() {
        let table = rows(|n| if n == 4 { 3 } else { n });
        let owners = [None, None, None, Some(104), Some(104), None, None, None];
        let images = pictures(&[1, 2, 3, 4, 4, 5, 6, 7]);
        let mut other = owners;
        other[4] = Some(105);
        let mut missing = table.clone();
        missing[1].captured = false;
        let mut inconsistent = table.clone();
        inconsistent[5].presented_frames = Some(107);
        for (mut input, clock) in [(table.clone(), other), (missing, owners), (inconsistent, owners)] {
            restore_held_positions(&mut input, &images, &clock);
            assert_eq!(input[3].frame_index, 3);
        }
        let mut different = table;
        restore_held_positions(&mut different, &pictures(&[1, 2, 3, 4, 5, 6, 7, 8]), &owners);
        assert_eq!(different[3].frame_index, 3);
    }

    #[test]
    fn four_ticks_between_reports_do_not_identify_a_single_picture() {
        let mut table = rows(|n| n);
        // Four 60fps positions apart, but the presentation counter advanced
        // by only two. The spare picture can be any of three positions.
        for (k, tick) in [0, 1, 3, 7, 9, 11, 12].iter().enumerate() {
            table[k].media_time = *tick as f64 / 60.0;
        }
        for k in 7..40 {
            let mut row = table.last().unwrap().clone();
            row.media_time += if k % 3 == 0 { 1.0 / 60.0 } else { 2.0 / 60.0 };
            row.frame_index += 1;
            row.presented_frames = Some(101 + k);
            table.push(row);
        }
        let images: Vec<_> = (0..41).map(picture).collect();
        assert_eq!(recover_unreported_frames(&mut table, &images), 0);
    }

    #[test]
    fn sparse_reports_need_one_recorded_tick_and_two_confirmed_ends() {
        use base64::Engine as _;
        let images: Vec<_> = (0..64).map(picture).collect();
        let drawn: Vec<_> = (0..64).map(|n| n as f64 * 1000.0 / 60.0).collect();
        let mut table = Vec::new();
        let mut source = Vec::new();
        let mut tick = 0;
        for k in 0..36 {
            let mut row = rows(|n| n)[0].clone();
            row.frame_index = tick;
            row.media_time = (drawn[tick].round()) / 1000.0;
            row.presented_frames = Some(tick as i64);
            source.push(SourceFrame {
                media_time: row.media_time, display_at: drawn[tick], presented_at: None,
                called_at: None, presented_frames: row.presented_frames, seek_id: None,
                thumb: Some(base64::engine::general_purpose::STANDARD.encode(&images[tick])),
            });
            table.push(row);
            tick += if k % 3 == 0 { 1 } else { 2 };
        }
        let mut shifted = images.clone();
        shifted[1] = images[0].clone();
        shifted[2] = images[1].clone();
        shifted[3] = images[2].clone();
        let mut wrong = table.clone();
        finish_picture_matching(&mut wrong, &shifted, &[], &source, &drawn);
        assert!(!wrong.iter().any(|r| r.frame_index == 2));
        let mut late = drawn.clone();
        late[2] = late[3] - 1.0;
        let mut delayed = table.clone();
        finish_picture_matching(&mut delayed, &images, &[], &source, &late);
        assert!(!delayed.iter().any(|r| r.frame_index == 2));
        assert_eq!(finish_picture_matching(&mut table, &images, &[], &source, &drawn), 23);
        assert!(table.iter().enumerate().all(|(i, r)| r.frame_index == i));
    }

    #[test]
    fn three_ticks_between_sparse_reports_have_no_middle_tick() {
        let mut table = rows(|n| n);
        // 60 Hz, mostly every other notification. A jump of two in the
        // presentation counter need not span two source positions.
        for (row, ms) in table.iter_mut().zip([0, 17, 50, 100, 133, 167, 183]) {
            row.media_time = ms as f64 / 1000.0;
        }
        let before = table.clone();
        assert_eq!(recover_unreported_frames(&mut table, &pictures(&[1, 2, 3, 4, 5, 6, 7, 8])), 0);
        assert_eq!(table, before);
    }

    #[test]
    fn rounded_timestamps_still_allow_one_missing_report() {
        for fps in [23.976, 24., 25., 29.97, 30., 50., 59.94, 60.] {
            for phase in 0..10 {
                let mut table = rows(|n| n);
                for row in &mut table {
                    let ms = 1000.0 * row.frame_index as f64 / fps + phase as f64 / 10.0;
                    row.media_time = ms.round() / 1000.0;
                }
                let images = pictures(&[1, 2, 3, 4, 5, 6, 7, 8]);
                assert_eq!(recover_unreported_frames(&mut table, &images), 1, "{fps} phase {phase}");
            }
        }
    }

    #[test]
    fn an_unreported_frame_gets_its_recorded_picture() {
        let mut table = rows(|n| n);
        assert_eq!(recover_unreported_frames(&mut table, &pictures(&[1, 2, 3, 4, 5, 6, 7, 8])), 1);
        assert_eq!(table.len(), 8);
        assert_eq!((table[3].frame_index, table[3].presented_frames), (3, Some(103)));
        assert!((table[3].media_time - 0.1).abs() < 1e-9);
        assert!(super::super::frames::find_clip_gaps(&table).is_empty());
    }

    #[test]
    fn a_picture_recorded_twice_in_the_gap_is_still_one_picture() {
        let mut table = rows(|n| if n > 3 { n + 1 } else { n });
        assert_eq!(recover_unreported_frames(&mut table, &pictures(&[1, 2, 3, 4, 4, 5, 6, 7, 8])), 1);
        assert_eq!(table[3].frame_index, 3);
    }

    #[test]
    fn a_gap_without_one_clear_picture_stays_a_gap() {
        // Not recorded, held from before, held into the next, and two different pictures.
        let late = |by: usize| move |n: usize| if n > 3 { n + by - 1 } else { n };
        for (by, seeds) in [
            (0, vec![1, 2, 3, 5, 6, 7, 8]),
            (1, vec![1, 2, 3, 3, 5, 6, 7, 8]),
            (1, vec![1, 2, 3, 5, 5, 6, 7, 8]),
            (2, vec![1, 2, 3, 4, 9, 5, 6, 7, 8]),
        ] {
            let mut table = rows(|n| if by == 0 && n > 3 { n - 1 } else { late(by.max(1))(n) });
            let before = table.clone();
            assert_eq!(recover_unreported_frames(&mut table, &pictures(&seeds)), 0, "{seeds:?}");
            assert_eq!(table, before);
        }
    }

    #[test]
    fn an_uncertain_neighbour_or_a_seek_is_left_alone() {
        let seeds = pictures(&[1, 2, 3, 4, 5, 6, 7, 8]);
        let spoil: [fn(&mut Vec<StoredFrame>); 6] = [
            |t| t[2].captured = false,
            |t| t[3].captured = false,
            |t| t[3].after_seek = true,
            |t| t[2].misaligned = true,
            |t| t[3].presented_frames = None,
            |t| t.iter_mut().for_each(|r| r.unconfirmed = true),
        ];
        for change in spoil {
            let mut table = rows(|n| n);
            change(&mut table);
            assert_eq!(recover_unreported_frames(&mut table, &seeds), 0);
            assert_eq!(table.len(), 7);
        }
    }
}
