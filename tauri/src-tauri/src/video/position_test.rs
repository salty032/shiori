//! Opt-in scoring for app/scripts/frame-test.cjs positions. Only the score is
//! logged. The masked images and the second match never enter the library.
use super::frames::SourceFrame;
use super::gap_pictures::finish_picture_matching;
use super::rematch::{rematch_from_pictures, RematchRefinement};
use base64::{engine::general_purpose::STANDARD, Engine};

const SIDE: usize = 32;
const MASK_START: usize = 27 * SIDE;

// Read the centre of the lower band (64 of 720 lines). Its hold code is zero
// because the label changes on every source frame, including held drawings.
fn marker(image: &[u8]) -> Option<(u32, u32)> {
    if image.len() != SIDE * SIDE {
        return None;
    }
    let word = image[30 * SIDE..31 * SIDE]
        .iter()
        .fold(0u32, |n, &x| (n << 1) | u32::from(x >= 128));
    let rate = word >> 28;
    let number = (word >> 12) & 0xffff;
    let mut check = 0x9e3 ^ rate;
    for shift in [0, 6, 12] {
        check = (check * 31 + ((number >> shift) & 63) + 7) % 4093;
    }
    (matches!(rate, 1 | 2) && (1..=4095).contains(&number) && check == word & 4095)
        .then_some((rate, number))
}

// A source position may appear in several consecutive captures. Count it once,
// and count it again after a seek if another position intervened. No browser
// report is required: losing the very first or last report is what we test.
fn unselected_positions(labels: &[(u32, u32)], used: &[bool]) -> Vec<u32> {
    let mut offset = 0;
    let mut omitted = Vec::new();
    for run in labels.chunk_by(|a, b| a == b) {
        let end = offset + run.len();
        if !used[offset..end].iter().any(|&selected| selected) {
            omitted.push(run[0].1);
        }
        offset = end;
    }
    omitted
}

pub(super) fn score(
    source: &[SourceFrame],
    drawn: &[f64],
    signatures: &[Vec<u8>],
) -> Result<String, &'static str> {
    score_rows(source, drawn, signatures, |_, _, _| {})
}

fn score_rows(
    source: &[SourceFrame],
    drawn: &[f64],
    signatures: &[Vec<u8>],
    mut observe: impl FnMut(Option<i64>, u32, Option<u32>),
) -> Result<String, &'static str> {
    if drawn.len() != signatures.len() || drawn.is_empty() {
        return Err("capture times unavailable");
    }
    if source.is_empty() || source.iter().any(|f| f.presented_frames.is_none()) {
        return Err("source counters unavailable");
    }
    let labels: Vec<_> = signatures
        .iter()
        .map(|image| marker(image))
        .collect::<Option<_>>()
        .ok_or("unreadable position band")?;
    let rate = labels[0].0;
    if labels.iter().any(|r| r.0 != rate) {
        return Err("mixed frame rates");
    }
    let mut masked = source.to_vec();
    for frame in &mut masked {
        let mut image = STANDARD
            .decode(frame.thumb.as_deref().ok_or("no thumbnail")?)
            .map_err(|_| "invalid thumbnail")?;
        if image.len() != SIDE * SIDE {
            return Err("invalid thumbnail size");
        }
        image[MASK_START..].fill(64);
        frame.thumb = Some(STANDARD.encode(image));
    }
    let mut pictures = signatures.to_vec();
    for image in &mut pictures {
        image[MASK_START..].fill(64);
    }
    let mut result =
        rematch_from_pictures(&masked, drawn, &pictures, true).ok_or("no matching table")?;
    // As in verify_clip_frames, finish all assignments before counting.
    // The answer band stays masked through recovery and held drawings.
    let owners = match &result.refined {
        Some(RematchRefinement::Thumbnails { clock: Some(report), .. }) => {
            report.capture_owners.as_slice()
        }
        _ => &[],
    };
    let recovered = finish_picture_matching(&mut result.matches, &pictures, owners, &masked, drawn);
    let fps = (if rate == 1 { 24000.0 } else { 30000.0 }) / 1001.0;
    let expected = |time: f64| (time * fps).round() as u32 + 1;
    let mut correct = 0;
    let mut wrong = 0;
    let mut missing = 0;
    let mut used = vec![false; drawn.len()];
    for row in &result.matches {
        observe(
            row.presented_frames,
            expected(row.media_time),
            row.captured.then(|| labels[row.frame_index].1),
        );
        if !row.captured {
            missing += 1;
        } else {
            used[row.frame_index] = true;
            if labels[row.frame_index].1 == expected(row.media_time) {
                correct += 1;
            } else {
                wrong += 1;
            }
        }
    }
    // Count an omitted edge only if its label exists in the recording and
    // the corresponding source notification lies outside the returned rows.
    let mut outside = 0;
    for (i, &time) in drawn.iter().enumerate() {
        if used[i] {
            continue;
        }
        if source.iter().any(|f| {
            (time - f.display_at).abs() < 100.0
                && expected(f.media_time) == labels[i].1
                && !result
                    .matches
                    .iter()
                    .any(|r| r.presented_frames == f.presented_frames)
        }) {
            outside += 1;
        }
    }
    let clock = match result.refined {
        Some(RematchRefinement::Thumbnails {
            clock: Some(report),
            ..
        }) => {
            let drift: String = report
                .drift
                .iter()
                .map(|v| match v {
                    Some(true) => '1',
                    Some(false) => '0',
                    None => '?',
                })
                .collect();
            format!(
                "delay_ms={:.2} samples={} drift={drift}",
                report.delay_ms, report.samples
            )
        }
        _ => "delay_ms=unavailable".to_owned(),
    };
    let unused = used.iter().filter(|&&u| !u).count();
    let omitted = unselected_positions(&labels, &used);
    let unselected = omitted.len();
    let first_unselected = omitted.first().map_or_else(|| "none".into(), u32::to_string);
    Ok(format!(
        "fps={fps:.3} rows={} correct={correct} wrong={wrong} missing={missing} unused={unused} outside={outside} recovered={recovered} unselected={unselected} first_unselected={first_unselected} {clock}",
        result.matches.len()
    ))
}

#[cfg(test)]
mod comparison;

#[cfg(test)]
mod tests {
    use super::*;

    fn picture(word: u32) -> Vec<u8> {
        let mut image = vec![64; SIDE * SIDE];
        for x in 0..SIDE {
            image[30 * SIDE + x] = if word & (1 << (31 - x)) == 0 { 0 } else { 255 };
        }
        image
    }

    #[test]
    fn reads_generator_labels_and_rejects_corrupt_bits() {
        assert_eq!(marker(&picture(0x102cff82)), Some((1, 719)));
        assert_eq!(marker(&picture(0x20383e56)), Some((2, 899)));
        assert_eq!(marker(&picture(0x20383e57)), None);
        assert_eq!(marker(&[]), None);
    }

    fn notifications(images: &[Vec<u8>]) -> Vec<SourceFrame> {
        images
            .iter()
            .enumerate()
            .map(|(i, image)| {
                let media_time = i as f64 * 1001.0 / 24000.0;
                SourceFrame {
                    media_time,
                    display_at: 1000.0 + media_time * 1000.0,
                    presented_at: None,
                    called_at: None,
                    seek_id: Some(0),
                    presented_frames: Some(i as i64 + 1),
                    thumb: Some(STANDARD.encode(image)),
                }
            })
            .collect()
    }

    #[test]
    fn counts_unused_positions_once_per_run_even_on_replay() {
        let labels = [(1, 7), (1, 7), (1, 8), (1, 8), (1, 7), (1, 7)];
        let used = [false, true, false, false, false, false];
        assert_eq!(unselected_positions(&labels, &used), [8, 7]);
    }

    #[test]
    fn scores_recovered_picture_without_using_its_answer_band() {
        let mut images = [
            0x10001996, 0x10002d57, 0x1000311b, 0x100044dc, 0x1000589d, 0x10006c5e, 0x10007022,
            0x100083e3, 0x100097a4, 0x1000ab65, 0x1000bf26, 0x1000c2ea,
        ]
        .map(picture);
        for (seed, image) in images.iter_mut().enumerate() {
            for (i, x) in image[..MASK_START].iter_mut().enumerate() {
                *x = ((i * (seed * 13 + 7)) ^ (seed * 53)) as u8;
            }
        }
        let mut source = notifications(&images);
        let drawn: Vec<_> = source.iter().map(|f| f.display_at + 5.0).collect();
        for (reports, number) in [(&source[1..], 1), (&source[..11], 12)] {
            let score = score(reports, &drawn, &images).unwrap();
            assert!(score.contains("wrong=0 missing=0"), "{score}");
            assert!(score.contains(&format!("unselected=1 first_unselected={number} ")), "{score}");
        }
        source.remove(5);
        let baseline = score(&source, &drawn, &images).unwrap();
        assert!(
            baseline
                .contains("rows=12 correct=12 wrong=0 missing=0 unused=0 outside=0 recovered=1 unselected=0 "),
            "{baseline}"
        );

        // Keep the picture, change only its label. The recovered row must
        // still be chosen, and this time counted as wrong.
        images[5][MASK_START..].copy_from_slice(&picture(0x1000589d)[MASK_START..]);
        let wrong = score(&source, &drawn, &images).unwrap();
        assert!(
            wrong.contains("rows=12 correct=11 wrong=1 missing=0 unused=0 outside=0 recovered=1"),
            "{wrong}"
        );

        // A different label alone cannot turn a held drawing into a new one.
        images[5] = images[4].clone();
        images[5][MASK_START..].copy_from_slice(&picture(0x10006c5e)[MASK_START..]);
        let held = score(&source, &drawn, &images).unwrap();
        assert!(
            held.contains("rows=11 ") && held.contains("recovered=0 "),
            "{held}"
        );
    }

    #[test]
    fn same_drawing_does_not_hide_swapped_positions() {
        let mut images = [0x10001996, 0x10002d57, 0x1000311b, 0x100044dc].map(picture);
        let source = notifications(&images);
        let drawn: Vec<_> = source.iter().map(|f| f.display_at + 5.0).collect();
        // With no transitions the time-only match omits one edge. Check that
        // the score accounts for it separately from the two swapped rows.
        let baseline = score(&source, &drawn, &images).unwrap();
        assert!(
            baseline.contains("correct=3 wrong=0 missing=0 unused=1 outside=1"),
            "{baseline}"
        );
        assert_eq!(source[1].thumb, Some(STANDARD.encode(&images[1])));
        images.swap(1, 2);
        let swapped = score(&source, &drawn, &images).unwrap();
        assert!(
            swapped.contains("correct=1 wrong=2 missing=0 unused=1 outside=1"),
            "{swapped}"
        );
        images[0].fill(0);
        assert_eq!(
            score(&source, &drawn, &images),
            Err("unreadable position band")
        );
    }
}
