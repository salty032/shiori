//! Give a source frame the browser never reported its own picture back, when the recording has it.
//! Rows are added only for pictures that were recorded; a frame is never made up from timing alone.
use super::frames::{median_interval, FrameVerify, StoredFrame};
use super::rematch::{cosine_sim, normalize_pixels, SAME_PICTURE};

/// Adds a row for each single unreported frame whose picture is unmistakable: both neighbours are
/// captured, and exactly one picture unlike either of them was recorded in between. A held drawing
/// looks the same as a missed capture, so those gaps stay gaps. Returns the number of added rows.
pub fn recover_unreported_frames(rows: &mut Vec<StoredFrame>, signatures: &[Vec<u8>]) -> usize {
    let times: Vec<f64> = rows.iter().map(|r| r.media_time).collect();
    let period = median_interval(&times, true);
    if !(period > 0.0) {
        return 0;
    }
    let mut found = Vec::new();
    for (k, pair) in rows.windows(2).enumerate() {
        let (a, b) = (&pair[0], &pair[1]);
        let usable = |r: &StoredFrame| r.captured && !r.misaligned && !r.unconfirmed;
        if !usable(a) || !usable(b) || b.after_seek {
            continue;
        }
        let (Some(from), Some(to)) = (a.presented_frames, b.presented_frames) else { continue };
        // The browser's own count and the media clock must both say that one frame is missing.
        if to - from != 2 || ((b.media_time - a.media_time) / period).round() != 2.0 {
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

#[cfg(test)]
mod tests {
    use super::*;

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
