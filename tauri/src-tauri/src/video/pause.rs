use super::ffmpeg::RecordingEncoder;
use std::{path::Path, process::Stdio, time::Duration};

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
