use super::ffmpeg::RecordingEncoder;
use std::{path::Path, process::Stdio, time::Duration};

use super::frames::StoredFrame;

// A long gap between pictures can also be capture lag. Only use positive
// player state from the selected tab; older extensions cannot identify pauses.
#[derive(Clone, Default)]
pub(super) struct PauseHistory {
    since: Option<f64>,
    completed: std::collections::VecDeque<(f64, f64)>,
}

impl PauseHistory {
    pub(super) fn observe(&mut self, now: f64, paused: Option<bool>) {
        // Keep more than the longest clip, including replay keyframe preroll.
        while self.completed.front().is_some_and(|&(_, end)| end < now - 60_000.) {
            self.completed.pop_front();
        }
        match paused {
            Some(true) => { self.since.get_or_insert(now); }
            Some(false) => {
                if let Some(start) = self.since.take() {
                    self.completed.push_back((start, now));
                }
            }
            None => {}
        }
    }

    pub(super) fn mark(&self, rows: &mut [StoredFrame], drawn: &[f64]) {
        let (Some(&first), Some(&last)) = (drawn.first(), drawn.last()) else { return };
        for (start, end) in self.completed.iter().copied().chain(self.since.map(|s| (s, last))) {
            if start.max(first) >= end.min(last) { continue; }
            // Attach to the last row before playback resumes. A later clip
            // trimmed to the resumed segment should not inherit this pause.
            let index = drawn.partition_point(|&time| time < end);
            mark_before(rows, index);
        }
    }
}

fn mark_before(rows: &mut [StoredFrame], index: usize) {
    let at = rows.partition_point(|row| row.frame_index < index).saturating_sub(1);
    if let Some(row) = rows.get_mut(at) { row.paused = true; }
}

pub(super) fn retain_pauses(old: &[StoredFrame], new: &mut [StoredFrame]) {
    for row in old.iter().filter(|row| row.paused) {
        mark_before(new, row.frame_index.saturating_add(1));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::video::frames::{build_clip_frames, decode_frames, encode_frames};

    #[test]
    fn only_confirmed_pauses_in_the_saved_window_interrupt_playback() {
        let pts = [0., 0.042, 3.042, 3.084];
        let drawn = [1000., 1042., 4042., 4084.];
        let mut rows = decode_frames("[[1,0,1],[1.042,1,1],[1.084,2,1],[1.126,3,1]]").unwrap();
        let mut history = PauseHistory::default();
        history.observe(10., Some(true));
        history.observe(1000., Some(false));
        history.observe(1050., None);
        history.mark(&mut rows, &drawn);
        assert!(!build_clip_frames(&pts, Some(&rows)).interrupted);
        history.observe(1050., Some(true));
        history.observe(4030., Some(false));
        history.mark(&mut rows, &drawn);
        let saved = decode_frames(&encode_frames(&rows)).unwrap();
        assert!(saved[1].paused && !saved[1].unconfirmed && !saved[1].after_seek);
        assert!(build_clip_frames(&pts, Some(&saved)).interrupted);
        assert!(!build_clip_frames(&pts, Some(&saved[2..])).interrupted);
        let mut rematched = saved.clone();
        rematched[1].paused = false;
        retain_pauses(&saved, &mut rematched);
        assert_eq!(rematched, saved);
        history.observe(4070., Some(true));
        history.mark(&mut rows, &drawn);
        assert!(rows[2].paused);
    }

    #[test]
    fn seek_at_start_does_not_block_a_continuous_trim() {
        let pts = [0., 0.042, 0.084];
        let mut rows = decode_frames("[[1,0,1],[2,1,1,0,0,2,-1,1],[2.042,2,1]]").unwrap();
        assert!(build_clip_frames(&pts, Some(&rows)).interrupted);
        assert!(!build_clip_frames(&pts, Some(&rows[1..])).interrupted);
        rows[1].after_seek = false;
        rows[0].media_time = 3.;
        assert!(build_clip_frames(&pts, Some(&rows)).interrupted);
    }
}

// Only the edges need rendering. Inside the clip, VFR timestamps already
// hold the last picture across the pause without adding source notifications.
pub(super) struct PauseEdges {
    skip: usize,
    offset_ms: u64,
    tail: Option<(usize, u64)>,
}

impl PauseEdges {
    pub(super) fn still_only(&self) -> bool {
        matches!(self.tail, Some((1, _)))
    }

    pub(super) fn plan(
        times: &mut Vec<f64>,
        signatures: &mut Vec<Vec<u8>>,
        start: f64,
        end: f64,
    ) -> Option<Self> {
        let first = *times.first()?;
        let start = start.max(first);
        let skip = times.partition_point(|&t| t <= start).saturating_sub(1);
        let offset_ms = (start - first).round() as u64;
        times.drain(..skip);
        if !signatures.is_empty() {
            signatures.drain(..skip);
        }
        times[0] = start;
        let tail = (end - times.last()? >= 1.0).then(|| {
            let count = times.len();
            times.push(end);
            if let Some(last) = signatures.last().cloned() {
                signatures.push(last);
            }
            (count, (end - start).round() as u64)
        });
        (skip > 0 || offset_ms > 0 || tail.is_some()).then_some(Self {
            skip,
            offset_ms,
            tail,
        })
    }

    pub(super) fn render(
        &self,
        ff: &Path,
        input: &Path,
        out: &Path,
        encoder: RecordingEncoder,
    ) -> Result<(), String> {
        use super::ffmpeg::{build_recording_ffmpeg_args, ffmpeg_command_low_priority};
        let mut filter = format!(
            "trim=start_frame={},settb=1/1000,setpts='max(0,PTS-{})'",
            self.skip, self.offset_ms
        );
        if let Some((count, end)) = self.tail {
            filter.push_str(&format!(
                ",tpad=stop_mode=clone:stop=1,setpts='if(eq(N,{count}),{end},PTS)'"
            ));
        }
        let mut args = build_recording_ffmpeg_args(encoder, out, 12_000_000, 4, "10", None);
        let source = args
            .iter()
            .position(|v| v == "pipe:0")
            .ok_or("missing replay input")?;
        args[source] = input.to_string_lossy().into_owned();
        if let Some(vf) = args.iter().position(|v| v == "-vf") {
            args[vf + 1] = format!("{filter},{}", args[vf + 1]);
        } else {
            args.splice(source + 1..source + 1, ["-vf".to_owned(), filter]);
        }
        let mut child = ffmpeg_command_low_priority(ff)
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| e.to_string())?;
        let status = super::ffmpeg::wait_child_with_timeout(&mut child, Duration::from_secs(300))?;
        if !status.success() {
            return Err(format!("Cannot render paused video: {status}"));
        }
        Ok(())
    }
}
