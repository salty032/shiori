//! Resolve repeated references after matching. Never infer extra source rows.
use super::frames::{median_interval, signatures_differ, StoredFrame};

/// Return the number of duplicate references removed. Recording times are in ms.
/// A repeated reference alone says nothing about capture success. Only redistribute
/// inside a complete run bounded by changes on both sides, preserving all flags.
pub fn spread_held_frames(rows: &mut [StoredFrame], sig: &[Vec<u8>], times: &[f64]) -> usize {
    spread_with_timing(rows, sig, times, None)
}

/// Only live matching has the source display clock. A saved table cannot
/// independently establish the phase at a clip boundary or after a stall.
pub(super) fn spread_with_timing(
    rows: &mut [StoredFrame],
    sig: &[Vec<u8>],
    times: &[f64],
    display: Option<&[f64]>,
) -> usize {
    if sig.len() != times.len()
        || sig.is_empty()
        || sig.iter().any(|s| s.len() != 1024)
        || rows.iter().any(|r| r.frame_index >= sig.len())
        || rows.windows(2).any(|w| w[0].frame_index > w[1].frame_index)
    {
        return 0;
    }
    let period =
        median_interval(&rows.iter().map(|r| r.media_time).collect::<Vec<_>>(), true) * 1000.0;
    if period <= 0.0 || !period.is_finite() {
        return 0;
    }
    let continuous = |a: &StoredFrame, b: &StoredFrame| {
        !b.after_seek
            && !a.misaligned
            && !b.misaligned
            && a.captured
            && b.captured
            && a.presented_frames
                .and_then(|n| n.checked_add(1))
                .is_some_and(|n| Some(n) == b.presented_frames)
            && ((b.media_time - a.media_time) * 1000.0 - period).abs() <= period * 0.1
    };
    let mut fixed = 0;
    let mut start = 0;
    let mut first = 0;
    let mut boundaries = Vec::new();
    for end in 1..=sig.len() {
        if end < sig.len() && !signatures_differ(&sig[end - 1], &sig[end]) {
            continue;
        }
        let lo = start;
        start = end;
        let from = first;
        while first < rows.len() && rows[first].frame_index < end {
            first += 1;
        }
        if end - lo < 2 || first - from != end - lo {
            continue;
        }
        let run = &rows[from..first];
        let repeats = run
            .windows(2)
            .filter(|w| w[0].frame_index == w[1].frame_index)
            .count();
        if repeats == 0 {
            continue;
        }
        // Normally require both neighboring drawings. At a clip edge or
        // immediately after a stall, use the intact side as a timing reference.
        let after_stall = from > 0
            && lo > 0
            && !rows[from - 1].captured
            && times[lo] - times[lo - 1] > period * 2.0;
        let left = from == 0 || after_stall;
        let right = first == rows.len();
        if (left && right) || ((left || right) && display.is_none()) {
            continue;
        }
        let start_row = if left { from } else { from - 1 };
        let stop_row = if right { first } else { first + 1 };
        let start_file = if left { lo } else { lo - 1 };
        let stop_file = if right { end } else { end + 1 };
        if !rows[start_row..stop_row]
            .windows(2)
            .all(|w| continuous(&w[0], &w[1]))
            || !times[start_file..stop_file]
                .windows(2)
                .all(|w| (0.0..=period * 1.75).contains(&(w[1] - w[0])) && w[1] > w[0])
            || rows[start_row..stop_row].iter().enumerate().any(|(j, r)| {
                let i = start_file + j;
                r.frame_index.abs_diff(i) > 1 || signatures_differ(&sig[r.frame_index], &sig[i])
            })
            || sig[lo..end].iter().any(|s| signatures_differ(&sig[lo], s))
        {
            continue;
        }
        if left || right {
            let anchor = if left { first } else { from - 1 };
            let frame = if left { end } else { lo - 1 };
            boundaries.push((from, first, lo, anchor, frame, repeats));
            continue;
        }
        for (j, row) in rows[from..first].iter_mut().enumerate() {
            row.frame_index = lo + j;
        }
        fixed += repeats;
    }
    // Resolve the neighboring run first: its first row can itself have been
    // shifted by thumbnail refinement.
    let Some(clock) = display.filter(|v| v.len() == rows.len()) else {
        return fixed;
    };
    for (from, stop, lo, anchor, frame, repeats) in boundaries {
        let delay = times[frame] - clock[anchor];
        if rows[anchor].frame_index != frame
            || rows[from].after_seek
            || !delay.is_finite()
            || !clock[from.min(anchor)..=anchor.max(stop - 1)]
                .windows(2)
                .all(|w| (w[1] - w[0] - period).abs() < period / 2.0)
            || !(from..stop)
                .all(|j| (times[lo + (j - from)] - clock[j] - delay).abs() < period / 2.0)
        {
            continue;
        }
        for (j, row) in rows[from..stop].iter_mut().enumerate() {
            row.frame_index = lo + j;
        }
        fixed += repeats;
    }
    fixed
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::video::frames::{decode_frames, encode_frames};

    fn fixture() -> (Vec<StoredFrame>, Vec<Vec<u8>>, Vec<f64>) {
        let rows = decode_frames(
            "[[0,0,1,0,0,1],[0.04,2,1,0,0,2],[0.08,3,1,0,0,3],[0.12,3,1,0,0,4],[0.16,4,1,0,0,5]]",
        )
        .unwrap();
        (
            rows,
            [0, 100, 100, 100, 200]
                .iter()
                .map(|&n| vec![n; 1024])
                .collect(),
            vec![0., 40., 80., 120., 160.],
        )
    }

    #[test]
    fn resolves_three_positions_and_preserves_source_rows() {
        let (mut rows, sig, t) = fixture();
        let mut expected = rows.clone();
        expected[1].frame_index = 1;
        expected[2].frame_index = 2;
        assert_eq!(spread_held_frames(&mut rows, &sig, &t), 1);
        assert_eq!(encode_frames(&rows), encode_frames(&expected));
        assert_eq!(spread_held_frames(&mut rows, &sig, &t), 0);
    }

    #[test]
    fn resolve_interior_before_using_it_as_a_display_clock_anchor() {
        let mut rows=decode_frames("[[0,1,1,0,0,1],[0.04,1,1,0,0,2],[0.08,3,1,0,0,3],[0.12,3,1,0,0,4],[0.16,5,1,0,0,5],[0.20,5,1,0,0,6]]").unwrap();
        let sig: Vec<_> = [0, 0, 100, 100, 200, 200]
            .into_iter()
            .map(|x| vec![x; 1024])
            .collect();
        let times = [8., 48., 88., 128., 168., 208.];
        let display = [0., 40., 80., 120., 160., 200.];
        let mut saved = rows.clone();
        assert_eq!(spread_held_frames(&mut saved, &sig, &times), 1);
        assert_eq!(
            spread_with_timing(&mut rows, &sig, &times, Some(&display)),
            3
        );
        assert!(rows.iter().enumerate().all(|(i, r)| r.frame_index == i));
        assert_eq!(
            spread_with_timing(&mut rows, &sig, &times, Some(&display)),
            0
        );
    }

    #[test]
    fn post_stall_requires_complete_run_and_consistent_display_clock() {
        let (mut rows, sig, _) = fixture();
        rows[0].captured = false;
        let times = [0., 345., 385., 425., 465.];
        let display = [300., 340., 380., 420., 460.];
        for case in 0..5 {
            let mut test = rows.clone();
            let mut clock = display;
            match case {
                0 => clock[1] -= 40.,
                1 => test[1].after_seek = true,
                2 => test[2].captured = false,
                3 => test[3].presented_frames = None,
                _ => test[1].frame_index = 0,
            }
            assert_eq!(spread_with_timing(&mut test, &sig, &times, Some(&clock)), 0);
        }
        assert_eq!(
            spread_with_timing(&mut rows, &sig, &times, Some(&display)),
            1
        );
        assert!(!rows[0].captured);
        assert!(rows.iter().enumerate().all(|(i, r)| r.frame_index == i));
    }

    #[test]
    fn leaves_ambiguous_runs_intact() {
        for case in 0..10 {
            let (mut rows, mut sig, mut t) = fixture();
            match case {
                0 => rows[2].after_seek = true,
                1 => rows[3].captured = false,
                2 => rows[2].misaligned = true,
                3 => rows[3].presented_frames = None,
                4 => rows[2].media_time = 0.11,
                5 => sig[1].fill(0),
                6 => t[2] = 40.,
                7 => t[3] = 155.,
                8 => sig[4].fill(100),
                _ => rows[2].presented_frames = Some(7),
            }
            let before = encode_frames(&rows);
            assert_eq!(spread_held_frames(&mut rows, &sig, &t), 0, "case {case}");
            assert_eq!(encode_frames(&rows), before);
        }
    }
}
