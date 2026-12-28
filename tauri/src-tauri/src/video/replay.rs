use std::collections::{HashMap, VecDeque};
use std::io::{self, BufWriter, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use chrono::Local;
use tauri::{AppHandle, Emitter, Manager};
use tokio::sync::Notify;

use crate::browser::bridge::ExtensionBridge;
use crate::browser::ws_server::{AppToExtensionMessage, ExtensionMessage, TabSource, TimecodeMessage};
use crate::capture::pipeline::{compute_video_crop, CaptureDoneEvent};
use crate::capture::thumb::{extract_video_thumb, thumb_path_for};
use crate::db::ShioriDb;
use crate::system::diag_log::{log_error, log_info, log_warn};
use crate::system::settings::SettingsStore;
use crate::types::Lang;
use crate::video::ffmpeg::{
    detect_recording_encoder, mux_video_and_pcm_audio, remux_video_only, RecordingEncoder,
};
use crate::video::frames::{
    count_frame_table, fit_source_period_ms, match_frames, video_bitrate_for, SourceFrame,
};
use crate::video::recorder::{finalize_outcome, resolve_video_output_size, verify_clip_frames};
use crate::win32::display::{
    display_at_point, enumerate_displays, find_browser_window_at_video, is_window_usable, DipRect,
    PhysicalRect,
};
use crate::win32::wasapi::{start_wasapi_ring_loopback, AudioRingBuffer, WasapiRingHandle};
use crate::win32::wgc::{
    encode_ebml_vint, start_wgc_replay_stream, WgcCrop, WgcRecordingConfig, WgcReplayHandle,
    WgcWindowTarget,
};

const WATCHER_POLL_MS: u64 = 600;
const TARGET_STALE_SECS: u64 = 12;
const PAUSE_GRACE_SECS: u64 = 4;
const PAUSE_RETAIN_SECS: u64 = 30;
const FRAME_FEED_REARM_MS: u64 = 2500;
const GEOMETRY_SETTLE_MS: u64 = 1200;
const MIN_REPLAY_WIDTH: u32 = 240;
const MIN_REPLAY_HEIGHT: u32 = 180;
const MAX_VIDEO_RING_BYTES: usize = 128 * 1024 * 1024;
const MAX_SOURCE_RING_FRAMES: usize = 4000;
const MIN_REPLAY_FRAMES: usize = 12;
const MIN_REPLAY_DURATION_MS: f64 = 400.0;
const RESUME_HEAD_SLACK_MS: f64 = 150.0;
const PAUSE_TAIL_SLACK_MS: f64 = 120.0;
const FROZEN_TIMECODE_PAUSE_MS: f64 = 1100.0;

#[derive(Debug, Clone)]
pub struct ReplayCluster {
    pub pts_ms: u64,
    pub is_keyframe: bool,
    /// Exact stream PTS (in ms) of every video frame (SimpleBlock) packed inside this cluster.
    /// FFmpeg's Matroska muxer groups multiple frames (e.g. a 10-frame GOP) into a single Cluster,
    /// so frame-level `drawn_at` and `signatures` must expand every block, not one per Cluster.
    pub frame_pts_ms: Vec<u64>,
    /// Cluster child elements excluding CRC-32 (`0xBF`) and Cluster Timestamp (`0xE7`).
    pub blocks_after_ts: Vec<u8>,
}

#[derive(Debug)]
struct VideoRingInner {
    header: Vec<u8>,
    clusters: VecDeque<ReplayCluster>,
    total_bytes: usize,
    drawn: VecDeque<(u64, f64, Vec<u8>)>,
    max_keep_ms: u64,
    width: u32,
    height: u32,
}

/// Bounded in-memory ring buffer of GOP-aligned encoded Matroska Clusters + 1ms capture timestamps.
/// Holds zero files on disk while buffering; slicing produces a spec-compliant MKV starting at 0ms.
#[derive(Clone)]
pub struct VideoRingBuffer {
    inner: Arc<Mutex<VideoRingInner>>,
}

pub struct ReplayVideoSnapshot {
    pub header: Vec<u8>,
    pub clusters: Vec<ReplayCluster>,
    pub drawn_at: Vec<f64>,
    pub signatures: Vec<Vec<u8>>,
    pub win_start_epoch_ms: f64,
    pub win_end_epoch_ms: f64,
    pub width: u32,
    pub height: u32,
}

impl VideoRingBuffer {
    pub fn new(replay_seconds: u64, width: u32, height: u32) -> Self {
        let keep_secs = replay_seconds.clamp(5, 30) + 4;
        Self {
            inner: Arc::new(Mutex::new(VideoRingInner {
                header: Vec::new(),
                clusters: VecDeque::with_capacity(1024),
                total_bytes: 0,
                drawn: VecDeque::with_capacity(1024),
                max_keep_ms: keep_secs * 1000,
                width,
                height,
            })),
        }
    }

    pub fn set_header(&self, header: Vec<u8>) {
        if let Ok(mut g) = self.inner.lock() {
            if g.header.is_empty() {
                g.header = header;
            }
        }
    }

    pub fn record_drawn_frame(&self, pts_ms: u64, captured_ms: f64, signature: Vec<u8>) {
        if let Ok(mut g) = self.inner.lock() {
            g.drawn.push_back((pts_ms, captured_ms, signature));
            let cutoff = pts_ms.saturating_sub(g.max_keep_ms + 5000);
            while let Some((front_pts, _, _)) = g.drawn.front() {
                if *front_pts < cutoff {
                    g.drawn.pop_front();
                } else {
                    break;
                }
            }
        }
    }

    pub fn push_cluster(&self, cluster: ReplayCluster) {
        if let Ok(mut g) = self.inner.lock() {
            let latest_pts = cluster.pts_ms;
            g.total_bytes += cluster.blocks_after_ts.len();
            g.clusters.push_back(cluster);

            // Find the latest keyframe at or before (latest_pts - max_keep_ms) so we always retain
            // a clean keyframe anchor covering at least `max_keep_ms`.
            let cutoff = latest_pts.saturating_sub(g.max_keep_ms);
            let mut drop_before = None;
            for (idx, c) in g.clusters.iter().enumerate() {
                if c.is_keyframe && c.pts_ms <= cutoff {
                    drop_before = Some(idx);
                }
                if c.pts_ms > cutoff {
                    break;
                }
            }
            if let Some(idx) = drop_before {
                for _ in 0..idx {
                    if let Some(old) = g.clusters.pop_front() {
                        g.total_bytes = g.total_bytes.saturating_sub(old.blocks_after_ts.len());
                    }
                }
            }

            // Hard RAM ceiling safety net (drops whole GOPs from the front if > 128 MB)
            while g.total_bytes > MAX_VIDEO_RING_BYTES && g.clusters.len() > 2 {
                let next_kf = g
                    .clusters
                    .iter()
                    .enumerate()
                    .skip(1)
                    .find(|(_, c)| c.is_keyframe)
                    .map(|(i, _)| i);
                let pop_n = next_kf.unwrap_or(1);
                for _ in 0..pop_n {
                    if let Some(old) = g.clusters.pop_front() {
                        g.total_bytes = g.total_bytes.saturating_sub(old.blocks_after_ts.len());
                    }
                }
            }
        }
    }

    pub fn snapshot_last(
        &self,
        replay_seconds: u64,
        play_start_epoch_ms: Option<f64>,
        play_end_epoch_ms: Option<f64>,
    ) -> Option<ReplayVideoSnapshot> {
        let g = self.inner.lock().ok()?;
        let buffered_frames: usize = g.clusters.iter().map(|c| c.frame_pts_ms.len()).sum();
        if g.header.is_empty() || buffered_frames < MIN_REPLAY_FRAMES {
            return None;
        }

        let drawn_map: HashMap<u64, (f64, &Vec<u8>)> = g
            .drawn
            .iter()
            .map(|(p, ep, sig)| (*p, (*ep, sig)))
            .collect();
        let first_all_pts = g.clusters.front()?.pts_ms;
        let anchor_all_epoch = drawn_map
            .get(&first_all_pts)
            .map(|(ep, _)| *ep)
            .or_else(|| {
                g.drawn
                    .iter()
                    .min_by_key(|(p, _, _)| p.abs_diff(first_all_pts))
                    .map(|(p, ep, _)| *ep + (first_all_pts as f64 - *p as f64))
            })?;
        let epoch_for_pts = |pts_ms: u64| -> f64 {
            drawn_map
                .get(&pts_ms)
                .map(|(ep, _)| *ep)
                .unwrap_or_else(|| {
                    anchor_all_epoch + (pts_ms.saturating_sub(first_all_pts) as f64)
                })
        };

        let cluster_epochs: Vec<f64> = g
            .clusters
            .iter()
            .map(|c| epoch_for_pts(c.pts_ms))
            .collect();

        // Trim any paused tail captured after the video was paused.
        let end_exclusive = if let Some(end_ep) = play_end_epoch_ms {
            let cutoff = end_ep + PAUSE_TAIL_SLACK_MS;
            match cluster_epochs.iter().rposition(|&ep| ep <= cutoff) {
                Some(last_idx) => last_idx + 1,
                None => return None,
            }
        } else {
            g.clusters.len()
        };
        if end_exclusive == 0 {
            return None;
        }

        let last_cluster = &g.clusters[end_exclusive - 1];
        let latest_pts = last_cluster
            .frame_pts_ms
            .last()
            .copied()
            .unwrap_or(last_cluster.pts_ms);
        let latest_ep = epoch_for_pts(latest_pts);
        let window_start_ep = latest_ep - (replay_seconds.clamp(5, 30) as f64) * 1000.0;

        // If continuous playback began more recently than `replay_seconds`, cut out the paused
        // prefix by anchoring on the first keyframe at or after playback resumed.
        // Never cuts held/still frames during playback because `play_start_epoch_ms` tracks
        // only actual browser play/pause state.
        let start = if let Some(play_start) = play_start_epoch_ms.filter(|&ps| ps > window_start_ep)
        {
            let head_floor = play_start - RESUME_HEAD_SLACK_MS;
            (0..end_exclusive)
                .find(|&idx| g.clusters[idx].is_keyframe && cluster_epochs[idx] >= head_floor)?
        } else {
            // Normal window: pick the latest keyframe at or before `window_start_ep`,
            // falling back to the earliest keyframe.
            let mut start_idx = None;
            let mut first_kf = None;
            for idx in 0..end_exclusive {
                if g.clusters[idx].is_keyframe {
                    if first_kf.is_none() {
                        first_kf = Some(idx);
                    }
                    if cluster_epochs[idx] <= window_start_ep {
                        start_idx = Some(idx);
                    }
                }
            }
            let anchor = start_idx.or(first_kf)?;
            // Leave room for the final frame and audio padding under the
            // import limit (30.5 seconds), including low frame rate capture.
            if latest_ep - cluster_epochs[anchor] > 30_250.0 {
                (anchor..end_exclusive).find(|&i| g.clusters[i].is_keyframe
                    && latest_ep - cluster_epochs[i] <= 30_000.0)?
            } else {
                anchor
            }
        };

        let clusters: Vec<ReplayCluster> = g
            .clusters
            .iter()
            .skip(start)
            .take(end_exclusive - start)
            .cloned()
            .collect();
        let total_frames: usize = clusters.iter().map(|c| c.frame_pts_ms.len()).sum();
        if total_frames < MIN_REPLAY_FRAMES {
            return None;
        }

        let mut drawn_at = Vec::with_capacity(total_frames);
        let mut signatures = Vec::with_capacity(total_frames);
        let mut all_sigs_present = true;
        for c in &clusters {
            for &fpts in &c.frame_pts_ms {
                if let Some(&(ep, sig)) = drawn_map.get(&fpts) {
                    drawn_at.push(ep);
                    if !sig.is_empty() {
                        signatures.push(sig.clone());
                    } else {
                        all_sigs_present = false;
                    }
                } else {
                    drawn_at.push(epoch_for_pts(fpts));
                    all_sigs_present = false;
                }
            }
        }
        if !all_sigs_present {
            signatures.clear();
        }
        let win_start = *drawn_at.first()?;
        let win_end = *drawn_at.last()?;
        if win_end - win_start < MIN_REPLAY_DURATION_MS {
            return None;
        }

        Some(ReplayVideoSnapshot {
            header: g.header.clone(),
            clusters,
            drawn_at,
            signatures,
            win_start_epoch_ms: win_start,
            win_end_epoch_ms: win_end,
            width: g.width,
            height: g.height,
        })
    }
}

// ── Streaming EBML Parser & Rebased Matroska Writer ──

fn read_ebml_id<R: Read>(r: &mut R, raw_out: &mut Vec<u8>) -> io::Result<Option<u32>> {
    let mut first = [0u8; 1];
    match r.read_exact(&mut first) {
        Ok(()) => {}
        Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => return Ok(None),
        Err(e) => return Err(e),
    }
    let b0 = first[0];
    if b0 == 0 {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "zero EBML ID byte"));
    }
    let len = (b0.leading_zeros() as usize) + 1;
    if len > 4 {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "EBML ID > 4 bytes"));
    }
    let mut buf = [0u8; 4];
    buf[0] = b0;
    if len > 1 {
        r.read_exact(&mut buf[1..len])?;
    }
    raw_out.extend_from_slice(&buf[..len]);
    let mut id = 0u32;
    for &b in &buf[..len] {
        id = (id << 8) | u32::from(b);
    }
    Ok(Some(id))
}

fn read_ebml_size<R: Read>(r: &mut R, raw_out: &mut Vec<u8>) -> io::Result<Option<u64>> {
    let mut first = [0u8; 1];
    r.read_exact(&mut first)?;
    let b0 = first[0];
    if b0 == 0 {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "zero EBML size byte"));
    }
    let len = (b0.leading_zeros() as usize) + 1;
    if len > 8 {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "EBML size > 8 bytes"));
    }
    let mut buf = [0u8; 8];
    buf[0] = b0;
    if len > 1 {
        r.read_exact(&mut buf[1..len])?;
    }
    raw_out.extend_from_slice(&buf[..len]);
    let mask = (1u8 << (8 - len)) - 1;
    let mut val = u64::from(b0 & mask);
    for &b in &buf[1..len] {
        val = (val << 8) | u64::from(b);
    }
    let unknown_sentinel = if len == 8 {
        (1u64 << 56) - 1
    } else {
        (1u64 << (7 * len)) - 1
    };
    if val == unknown_sentinel {
        Ok(None)
    } else {
        Ok(Some(val))
    }
}

fn slice_read_id(data: &[u8], pos: usize) -> Option<(u32, usize)> {
    let b0 = *data.get(pos)?;
    if b0 == 0 {
        return None;
    }
    let len = (b0.leading_zeros() as usize) + 1;
    if len > 4 || pos + len > data.len() {
        return None;
    }
    let mut id = 0u32;
    for &b in &data[pos..pos + len] {
        id = (id << 8) | u32::from(b);
    }
    Some((id, pos + len))
}

fn slice_read_size(data: &[u8], pos: usize) -> Option<(u64, usize)> {
    let b0 = *data.get(pos)?;
    if b0 == 0 {
        return None;
    }
    let len = (b0.leading_zeros() as usize) + 1;
    if len > 8 || pos + len > data.len() {
        return None;
    }
    let mask = (1u8 << (8 - len)) - 1;
    let mut val = u64::from(b0 & mask);
    for &b in &data[pos + 1..pos + len] {
        val = (val << 8) | u64::from(b);
    }
    Some((val, pos + len))
}

fn parse_cluster_payload(payload: &[u8]) -> Option<ReplayCluster> {
    let mut pos = 0usize;
    let mut pts_ms: Option<u64> = None;
    let mut is_keyframe = false;
    let mut checked_first_block = false;
    let mut rel_frame_offsets: Vec<i16> = Vec::with_capacity(16);
    let mut blocks_after_ts = Vec::with_capacity(payload.len());

    while pos < payload.len() {
        let elem_start = pos;
        let (cid, p2) = slice_read_id(payload, pos)?;
        let (csz, p3) = slice_read_size(payload, p2)?;
        let end = p3.checked_add(csz as usize)?;
        if end > payload.len() {
            break;
        }
        match cid {
            0xBF => {
                // Skip CRC-32 so rebased timestamps never fail CRC validation
            }
            0xE7 => {
                let mut v = 0u64;
                for &b in &payload[p3..end] {
                    v = (v << 8) | u64::from(b);
                }
                pts_ms = Some(v);
            }
            0xA3 => {
                if let Some((_, after_track)) = slice_read_size(payload, p3) {
                    if after_track + 3 <= end {
                        let rel_ts =
                            i16::from_be_bytes([payload[after_track], payload[after_track + 1]]);
                        rel_frame_offsets.push(rel_ts);
                        if !checked_first_block {
                            checked_first_block = true;
                            is_keyframe = (payload[after_track + 2] & 0x80) != 0;
                        }
                    }
                }
                blocks_after_ts.extend_from_slice(&payload[elem_start..end]);
            }
            _ => {
                blocks_after_ts.extend_from_slice(&payload[elem_start..end]);
            }
        }
        pos = end;
    }

    let base_pts = pts_ms?;
    let frame_pts_ms = if rel_frame_offsets.is_empty() {
        vec![base_pts]
    } else {
        rel_frame_offsets
            .into_iter()
            .map(|rel| base_pts.saturating_add_signed(i64::from(rel)))
            .collect()
    };

    Some(ReplayCluster {
        pts_ms: base_pts,
        is_keyframe,
        frame_pts_ms,
        blocks_after_ts,
    })
}

/// Continuously reads a Matroska byte stream (from FFmpeg `pipe:1`), captures the EBML/Segment
/// header, and pushes parsed GOP Clusters into `ring` until EOF.
pub fn ingest_matroska_stream<R: Read>(mut reader: R, ring: &VideoRingBuffer) {
    const EBML_SEGMENT_ID: u32 = 0x1853_8067;
    const EBML_CLUSTER_ID: u32 = 0x1F43_B675;
    const UNKNOWN_SIZE: [u8; 8] = [0x01, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff];

    let mut header_buf = Vec::with_capacity(2048);
    let mut header_sealed = false;
    let mut raw_tag = Vec::with_capacity(16);

    loop {
        raw_tag.clear();
        let Ok(Some(eid)) = read_ebml_id(&mut reader, &mut raw_tag) else {
            break;
        };
        let Ok(size_opt) = read_ebml_size(&mut reader, &mut raw_tag) else {
            break;
        };

        if eid == EBML_SEGMENT_ID {
            if !header_sealed {
                header_buf.extend_from_slice(&[0x18, 0x53, 0x80, 0x67]);
                header_buf.extend_from_slice(&UNKNOWN_SIZE);
            }
            continue;
        }

        let Some(sz) = size_opt else {
            // Unexpected unknown-size non-Segment element: stop cleanly
            break;
        };
        if sz > 64 * 1024 * 1024 {
            break;
        }
        let mut payload = vec![0u8; sz as usize];
        if reader.read_exact(&mut payload).is_err() {
            break;
        }

        if eid == EBML_CLUSTER_ID {
            if !header_sealed {
                header_sealed = true;
                ring.set_header(std::mem::take(&mut header_buf));
            }
            if let Some(cluster) = parse_cluster_payload(&payload) {
                ring.push_cluster(cluster);
            }
        } else if !header_sealed {
            header_buf.extend_from_slice(&raw_tag);
            header_buf.extend_from_slice(&payload);
        }
    }
}

fn encode_ebml_uint(value: u64) -> Vec<u8> {
    if value == 0 {
        return vec![0];
    }
    let bytes = value.to_be_bytes();
    let first_nz = bytes.iter().position(|&b| b != 0).unwrap_or(7);
    bytes[first_nz..].to_vec()
}

/// Serializes `header + clusters` into a spec-compliant Matroska file whose timestamps are
/// cleanly rebased to start at exact `0ms`.
pub fn write_rebased_mkv(
    path: &Path,
    header: &[u8],
    clusters: &[ReplayCluster],
) -> io::Result<()> {
    let file = std::fs::File::create(path)?;
    let mut w = BufWriter::with_capacity(256 * 1024, file);
    w.write_all(header)?;
    let Some(first) = clusters.first() else {
        return Ok(());
    };
    let base_pts = first.pts_ms;
    let mut prefix = Vec::with_capacity(32);

    for c in clusters {
        let rel_ts = c.pts_ms.saturating_sub(base_pts);
        let ts_bytes = encode_ebml_uint(rel_ts);
        let body_len = 2 + ts_bytes.len() + c.blocks_after_ts.len();

        prefix.clear();
        prefix.extend_from_slice(&[0x1f, 0x43, 0xb6, 0x75]); // Cluster ID
        encode_ebml_vint(body_len as u64, &mut prefix);
        prefix.push(0xe7); // Timestamp ID
        prefix.push(0x80 | (ts_bytes.len() as u8));
        prefix.extend_from_slice(&ts_bytes);

        w.write_all(&prefix)?;
        w.write_all(&c.blocks_after_ts)?;
    }
    w.flush()
}

// ── Replay Session Manager ──

#[derive(Debug, Clone, PartialEq, Eq)]
struct SessionKey {
    hwnd: Option<usize>,
    dev_name: String,
    crop: (u32, u32, u32, u32),
    output_size: Option<(u32, u32)>,
    encoder: RecordingEncoder,
    replay_seconds: u64,
}

/// Filters out tiny hover previews and videos that are mostly scrolled off-screen (e.g. 1704x148).
fn is_replay_geometry_valid(crop_w: u32, crop_h: u32, video_size: Option<(u32, u32)>) -> bool {
    if crop_w < MIN_REPLAY_WIDTH || crop_h < MIN_REPLAY_HEIGHT {
        return false;
    }
    if let Some((vw, vh)) = video_size {
        if vw > 0 && vh > 0 {
            let src_ar = f64::from(vw) / f64::from(vh);
            let crop_ar = f64::from(crop_w) / f64::from(crop_h);
            let ratio = (crop_ar / src_ar).max(src_ar / crop_ar);
            if ratio > 1.8 {
                return false;
            }
        }
    }
    true
}

/// Debounces Replay Buffer start/restart so scrolling, resizing, or hovering previews
/// does not thrash WGC/FFmpeg/WASAPI processes.
#[derive(Default)]
struct GeometryStabilityGate {
    pending: Option<(SessionKey, Instant)>,
}

impl GeometryStabilityGate {
    fn reset(&mut self) {
        self.pending = None;
    }

    fn is_settled(&mut self, key: &SessionKey, now: Instant) -> bool {
        match &self.pending {
            Some((prev, since)) if prev == key => {
                if now.saturating_duration_since(*since) >= Duration::from_millis(GEOMETRY_SETTLE_MS)
                {
                    self.pending = None;
                    true
                } else {
                    false
                }
            }
            _ => {
                self.pending = Some((key.clone(), now));
                false
            }
        }
    }
}

fn retain_paused_replay(elapsed: Duration, original: Option<&str>, current: Option<&str>) -> bool {
    elapsed < Duration::from_secs(PAUSE_RETAIN_SECS) && original == current
}

struct ActiveReplaySession {
    source: TabSource,
    url: Option<String>,
    frozen_since: Option<Instant>,
    key: SessionKey,
    video_ring: VideoRingBuffer,
    audio_ring: AudioRingBuffer,
    stop_flag: Arc<AtomicBool>,
    wgc_handle: Option<WgcReplayHandle>,
    wasapi_handle: Option<WasapiRingHandle>,
}

impl ActiveReplaySession {
    fn is_alive(&self) -> bool {
        self.wgc_handle.as_ref().is_some_and(|h| h.is_alive())
    }

    // Stop capture without dropping the rings needed by a save during pause.
    fn freeze(&mut self) {
        self.stop_flag.store(true, Ordering::SeqCst);
        let video = self.wgc_handle.take();
        let audio = self.wasapi_handle.take();
        if video.is_none() && audio.is_none() {
            return;
        }
        std::thread::spawn(move || {
            if let Some(h) = video {
                h.stop();
            }
            if let Some(a) = audio {
                a.finish();
            }
        });
    }

    // Synchronous teardown used on app exit so background FFmpeg/WASAPI workers never outlive
    // the Shiori process.
    fn stop_sync(&mut self) {
        self.stop_flag.store(true, Ordering::SeqCst);
        if let Some(h) = self.wgc_handle.take() {
            h.stop();
        }
        if let Some(a) = self.wasapi_handle.take() {
            a.finish();
        }
    }
}

impl Drop for ActiveReplaySession {
    fn drop(&mut self) {
        if self.wgc_handle.is_some() || self.wasapi_handle.is_some() {
            self.stop_sync();
        }
    }
}

/// Tracks browser playback vs. pause transitions in wall-clock epoch ms so Replay Buffer
/// trims paused prefixes/tails without ever touching held/still frames during playback.
#[derive(Debug, Default)]
struct PlaybackTimeline {
    source: Option<TabSource>,
    is_playing: bool,
    continuous_play_start_ms: Option<f64>,
    paused_since_ms: Option<f64>,
    last_media_time: Option<f64>,
    same_media_time_since_ms: Option<f64>,
    last_url: Option<String>,
}

impl PlaybackTimeline {
    fn on_target(&mut self, tc: &TimecodeMessage, now_ms: f64) {
        if self.source != Some(tc.source) {
            *self = Self { source: Some(tc.source), ..Self::default() };
        }
        if tc.video_rect.is_some() {
            self.on_timecode(now_ms, tc.playing, tc.current_time, tc.url.as_deref());
        }
    }

    fn on_timecode(
        &mut self,
        now_ms: f64,
        playing: Option<bool>,
        current_time: Option<f64>,
        url: Option<&str>,
    ) {
        let url_changed = match (self.last_url.as_deref(), url) {
            (Some(prev), Some(curr)) => prev != curr,
            _ => false,
        };
        if let Some(u) = url {
            if self.last_url.as_deref() != Some(u) {
                self.last_url = Some(u.to_string());
            }
        }

        match playing {
            Some(true) => {
                self.same_media_time_since_ms = None;
                if !self.is_playing || url_changed {
                    self.is_playing = true;
                    self.continuous_play_start_ms = Some(now_ms);
                    self.paused_since_ms = None;
                }
            }
            Some(false) => {
                self.same_media_time_since_ms = None;
                if self.is_playing {
                    self.is_playing = false;
                    self.paused_since_ms = Some(now_ms);
                } else if self.paused_since_ms.is_none() {
                    self.paused_since_ms = Some(now_ms);
                }
            }
            None => {
                // Fallback for older/unreloaded extension: detect pause from frozen currentTime.
                // During playback, currentTime advances even on completely static held anime shots.
                if let Some(ct) = current_time {
                    match self.last_media_time {
                        Some(prev) if (ct - prev).abs() <= 0.01 && !url_changed => {
                            let since = *self.same_media_time_since_ms.get_or_insert(now_ms);
                            if now_ms - since >= FROZEN_TIMECODE_PAUSE_MS && self.is_playing {
                                self.is_playing = false;
                                self.paused_since_ms = Some(since);
                            }
                        }
                        _ => {
                            self.same_media_time_since_ms = None;
                            if !self.is_playing || url_changed {
                                self.is_playing = true;
                                self.continuous_play_start_ms = Some(now_ms);
                                self.paused_since_ms = None;
                            }
                        }
                    }
                }
            }
        }
        if let Some(ct) = current_time {
            self.last_media_time = Some(ct);
        }
    }

    fn on_video_frame(&mut self, display_at_ms: f64, media_time: f64) {
        let advanced = self
            .last_media_time
            .map(|prev| (media_time - prev).abs() > 0.001)
            .unwrap_or(true);
        if advanced {
            self.same_media_time_since_ms = None;
            if !self.is_playing {
                self.is_playing = true;
                self.continuous_play_start_ms = Some(display_at_ms);
                self.paused_since_ms = None;
            }
            self.last_media_time = Some(media_time);
        }
    }

    fn is_paused(&self) -> bool {
        !self.is_playing && self.paused_since_ms.is_some()
    }

    fn trim_bounds(&self) -> (Option<f64>, Option<f64>) {
        (self.continuous_play_start_ms, self.paused_since_ms)
    }
}

/// Manages the background GPU Replay Buffer lifecycle and instant-save (`Alt+R`).
#[derive(Clone)]
pub struct ReplayManager {
    active: Arc<Mutex<Option<ActiveReplaySession>>>,
    suspended: Arc<AtomicBool>,
    saving: Arc<AtomicBool>,
    start_failed: Arc<AtomicBool>,
    source_frames: Arc<Mutex<VecDeque<SourceFrame>>>,
    last_source_frame_at: Arc<Mutex<Option<Instant>>>,
    playback: Arc<Mutex<PlaybackTimeline>>,
    wake: Arc<Notify>,
}

impl Default for ReplayManager {
    fn default() -> Self {
        Self {
            active: Arc::new(Mutex::new(None)),
            suspended: Arc::new(AtomicBool::new(false)),
            saving: Arc::new(AtomicBool::new(false)),
            start_failed: Arc::new(AtomicBool::new(false)),
            source_frames: Arc::new(Mutex::new(VecDeque::with_capacity(1024))),
            last_source_frame_at: Arc::new(Mutex::new(None)),
            playback: Arc::new(Mutex::new(PlaybackTimeline::default())),
            wake: Arc::new(Notify::new()),
        }
    }
}

impl ReplayManager {
    pub(crate) fn recording_or_saving(&self) -> bool {
        self.saving.load(Ordering::SeqCst)
            || self.active.try_lock().map_or(true, |active| {
                active.as_ref().is_some_and(|session| session.frozen_since.is_none())
            })
    }

    fn can_run(&self, enabled: bool, connected: bool, manual_busy: bool) -> bool {
        enabled && connected && !manual_busy && !self.suspended.load(Ordering::SeqCst)
    }

    pub fn notify_settings_changed(&self) {
        self.wake.notify_one();
    }

    pub fn suspend_for_recording(&self, bridge: &ExtensionBridge) {
        self.suspended.store(true, Ordering::SeqCst);
        self.stop_active(bridge);
    }

    pub fn resume_after_recording(&self) {
        self.suspended.store(false, Ordering::SeqCst);
        self.wake.notify_one();
    }

    pub fn stop_all(&self, bridge: &ExtensionBridge) {
        self.suspended.store(true, Ordering::SeqCst);
        let taken = self.active.lock().ok().and_then(|mut g| g.take());
        if let Some(mut sess) = taken {
            log_info("[replay] stopped background buffer (shutdown)");
            bridge
                .hub()
                .broadcast(&AppToExtensionMessage::ReplayFrames { active: false });
            sess.stop_sync();
        }
        if let Ok(mut sf) = self.source_frames.lock() {
            sf.clear();
        }
        if let Ok(mut t) = self.last_source_frame_at.lock() {
            *t = None;
        }
    }

    pub(crate) fn stop_active(&self, bridge: &ExtensionBridge) {
        let taken = self.active.lock().ok().and_then(|mut g| g.take());
        if let Some(mut sess) = taken {
            log_info("[replay] stopped background buffer");
            bridge
                .hub()
                .broadcast(&AppToExtensionMessage::ReplayFrames { active: false });
            if sess.wgc_handle.is_some() || sess.wasapi_handle.is_some() {
                sess.freeze();
            }
        }
        if let Ok(mut sf) = self.source_frames.lock() {
            sf.clear();
        }
        if let Ok(mut t) = self.last_source_frame_at.lock() {
            *t = None;
        }
    }

    // Only the bridge's selected tab may advance the replay clock.
    pub(crate) fn on_target_timecode(&self, tc: &TimecodeMessage) {
        let now_ms = SystemTime::now().duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs_f64() * 1000.0).unwrap_or(0.0);
        if let Ok(mut pb) = self.playback.lock() {
            pb.on_target(tc, now_ms);
        }
    }

    /// Spawns the lightweight background lifecycle watcher and source-frame collector.
    /// Does almost zero work when `replay_enabled == false`.
    pub fn start_watcher(
        &self,
        app: AppHandle,
        settings_store: SettingsStore,
        bridge: ExtensionBridge,
        ffmpeg_path: PathBuf,
    ) {
        // 1. Lightweight source-frame + playback-state collector
        let active_ref = self.active.clone();
        let sf_ref = self.source_frames.clone();
        let last_sf_at_ref = self.last_source_frame_at.clone();
        let playback_ref = self.playback.clone();
        let mut frame_rx = bridge.hub().subscribe();
        tauri::async_runtime::spawn(async move {
            loop {
                match frame_rx.recv().await {
                    Ok(ExtensionMessage::Frame {
                        source,
                        media_time,
                        display_at,
                        presented_frames,
                        seek_id,
                        presented_at,
                        called_at,
                        thumb,
                    }) => {
                        let running = active_ref.lock().is_ok_and(|g| {
                            g.as_ref().is_some_and(|sess| sess.source == source)
                        });
                        if !running {
                            continue;
                        }
                        if let Ok(mut pb) = playback_ref.lock() {
                            if pb.source != Some(source) {
                                continue;
                            }
                            pb.on_video_frame(display_at, media_time);
                        }
                        if let Ok(mut t) = last_sf_at_ref.lock() {
                            *t = Some(Instant::now());
                        }
                        if let Ok(mut q) = sf_ref.lock() {
                            q.push_back(SourceFrame {
                                media_time,
                                display_at,
                                presented_at,
                                called_at,
                                presented_frames: presented_frames.map(|v| v.round() as i64),
                                seek_id,
                                thumb,
                            });
                            let cutoff = display_at - 38_000.0;
                            while let Some(front) = q.front() {
                                if front.display_at < cutoff || q.len() > MAX_SOURCE_RING_FRAMES {
                                    q.pop_front();
                                } else {
                                    break;
                                }
                            }
                        }
                    }
                    Ok(_) => {}
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                }
            }
        });

        // 2. Lifecycle watcher
        let mgr = self.clone();
        tauri::async_runtime::spawn(async move {
            let mut paused_since: Option<Instant> = None;
            let mut last_rearm_sent = Instant::now() - Duration::from_secs(10);
            let mut stability_gate = GeometryStabilityGate::default();
            loop {
                let _ = tokio::time::timeout(
                    Duration::from_millis(WATCHER_POLL_MS),
                    mgr.wake.notified(),
                )
                .await;

                let settings = settings_store.get();
                let manual_busy = app
                    .try_state::<crate::commands::AppState>()
                    .map(|s| s.recorder.is_in_progress())
                    .unwrap_or(false);

                if !mgr.can_run(settings.replay_enabled, bridge.hub().has_clients(), manual_busy)
                    || !ffmpeg_path.is_file()
                {
                    paused_since = None;
                    stability_gate.reset();
                    mgr.stop_active(&bridge);
                    continue;
                }

                let (tc_opt, tc_age, browser_win_opt, video_rect_opt, browser_fs) =
                    bridge.snapshot_target();
                let (playing_opt, frame_dur_ms) = bridge.snapshot_replay_state();

                let timeline_paused = mgr
                    .playback
                    .lock()
                    .map(|pb| pb.is_paused())
                    .unwrap_or(false);
                let is_paused = playing_opt == Some(false)
                    || (playing_opt.is_none() && timeline_paused);
                let stale = tc_age
                    .map(|a| a > Duration::from_secs(TARGET_STALE_SECS))
                    .unwrap_or(true);
                if is_paused {
                    let since = *paused_since.get_or_insert_with(Instant::now);
                    let Ok(mut active) = mgr.active.lock() else {
                        continue;
                    };
                    let Some(sess) = active.as_mut() else {
                        paused_since = None;
                        stability_gate.reset();
                        continue;
                    };
                    let window_ok = sess.key.hwnd.is_none_or(is_window_usable);
                    let retain = window_ok
                        && tc_opt.as_ref().is_some_and(|tc| {
                            sess.source == tc.source
                                && retain_paused_replay(
                                    since.elapsed(),
                                    sess.url.as_deref(),
                                    tc.url.as_deref(),
                                )
                        });
                    if !retain || browser_win_opt.is_none() || video_rect_opt.is_none() {
                        drop(active);
                        paused_since = None;
                        stability_gate.reset();
                        mgr.stop_active(&bridge);
                        continue;
                    }
                    if since.elapsed() >= Duration::from_secs(PAUSE_GRACE_SECS) {
                        stability_gate.reset();
                        if sess.wgc_handle.is_some() {
                            sess.frozen_since = Some(since);
                            sess.freeze();
                            drop(active);
                            bridge.hub().broadcast(&AppToExtensionMessage::ReplayFrames {
                                active: false,
                            });
                        }
                        continue;
                    }
                } else {
                    paused_since = None;
                }

                let (Some(tc), Some(browser_win), Some(video_rect)) =
                    (tc_opt, browser_win_opt, video_rect_opt)
                else {
                    stability_gate.reset();
                    mgr.stop_active(&bridge);
                    continue;
                };
                if stale || video_rect.width <= 10.0 || video_rect.height <= 10.0 {
                    stability_gate.reset();
                    mgr.stop_active(&bridge);
                    continue;
                }

                let displays = enumerate_displays();
                let cx = browser_win.left + browser_win.width / 2.0;
                let cy = browser_win.top + browser_win.height / 2.0;
                let Some(display) = display_at_point(&displays, cx, cy).cloned() else {
                    stability_gate.reset();
                    mgr.stop_active(&bridge);
                    continue;
                };
                let Some(phys_crop) = compute_video_crop(
                    browser_win,
                    video_rect,
                    browser_fs,
                    display.physical.width as u32,
                    display.physical.height as u32,
                    display.clone(),
                ) else {
                    stability_gate.reset();
                    mgr.stop_active(&bridge);
                    continue;
                };
                let video_dims = tc
                    .video_size
                    .map(|v| (v.width.round().max(0.0) as u32, v.height.round().max(0.0) as u32));
                if !is_replay_geometry_valid(phys_crop.w, phys_crop.h, video_dims) {
                    stability_gate.reset();
                    mgr.stop_active(&bridge);
                    continue;
                }

                let browser_window = compute_video_crop(
                    browser_win,
                    video_rect,
                    browser_fs,
                    display.dip.width.round().max(1.0) as u32,
                    display.dip.height.round().max(1.0) as u32,
                    display.clone(),
                )
                .and_then(|dip_crop| {
                    let video_dip = DipRect {
                        x: display.dip.x + f64::from(dip_crop.x),
                        y: display.dip.y + f64::from(dip_crop.y),
                        width: f64::from(dip_crop.w),
                        height: f64::from(dip_crop.h),
                    };
                    let browser_dip = DipRect {
                        x: browser_win.left,
                        y: browser_win.top,
                        width: browser_win.width,
                        height: browser_win.height,
                    };
                    find_browser_window_at_video(&displays, video_dip, browser_dip)
                });
                let Some(bw) = browser_window else {
                    // Browser window minimized or closed
                    stability_gate.reset();
                    mgr.stop_active(&bridge);
                    continue;
                };

                let replay_seconds = settings.replay_seconds.clamp(5, 30) as u64;
                let output_size = resolve_video_output_size(
                    phys_crop.w,
                    phys_crop.h,
                    phys_crop.inset,
                    settings.capture_resize,
                    tc.video_size,
                );
                let encoder = detect_recording_encoder(&ffmpeg_path);
                let desired_key = SessionKey {
                    hwnd: Some(bw.hwnd),
                    dev_name: display.device_name.clone(),
                    crop: (phys_crop.x, phys_crop.y, phys_crop.w, phys_crop.h),
                    output_size,
                    encoder,
                    replay_seconds,
                };

                let already_ok = mgr
                    .active
                    .lock()
                    .ok()
                    .and_then(|g| g.as_ref().map(|s| s.key == desired_key && s.source == tc.source && s.url == tc.url && s.is_alive()))
                    .unwrap_or(false);
                if already_ok {
                    stability_gate.reset();
                    // Re-arm frame reporting after an extension reconnect.
                    let feed_quiet = playing_opt != Some(false)
                        && mgr
                            .last_source_frame_at
                            .lock()
                            .ok()
                            .and_then(|g| *g)
                            .map(|t| t.elapsed() >= Duration::from_millis(FRAME_FEED_REARM_MS))
                            .unwrap_or(true);
                    if feed_quiet
                        && last_rearm_sent.elapsed() >= Duration::from_millis(FRAME_FEED_REARM_MS)
                    {
                        last_rearm_sent = Instant::now();
                        bridge
                            .hub()
                            .broadcast(&AppToExtensionMessage::ReplayFrames { active: true });
                    }
                    continue;
                }

                // Tear down stale or mismatched session, then wait for geometry to settle
                // before spawning a new WGC/FFmpeg/WASAPI pipeline.
                mgr.stop_active(&bridge);
                if !stability_gate.is_settled(&desired_key, Instant::now()) {
                    continue;
                }

                let even_w = (phys_crop.w & !1).max(2);
                let even_h = (phys_crop.h & !1).max(2);
                let (out_w, out_h) = output_size
                    .map(|(w, h)| ((w & !1).max(2).min(even_w), (h & !1).max(2).min(even_h)))
                    .unwrap_or((even_w, even_h));

                let video_ring = VideoRingBuffer::new(replay_seconds, out_w, out_h);
                let audio_ring = AudioRingBuffer::new(replay_seconds + 5);
                let stop_flag = Arc::new(AtomicBool::new(false));

                let hint_fps = frame_dur_ms.filter(|&d| d > 0.0).map(|d| 1000.0 / d);
                let bitrate_bps = video_bitrate_for(60.0, hint_fps);
                let wgc_crop = WgcCrop {
                    x: phys_crop.x,
                    y: phys_crop.y,
                    width: phys_crop.w,
                    height: phys_crop.h,
                };
                let wgc_window_target = Some(WgcWindowTarget {
                    hwnd: bw.hwnd,
                    video_screen_rect: PhysicalRect {
                        x: display.physical.x + phys_crop.x as i32,
                        y: display.physical.y + phys_crop.y as i32,
                        width: phys_crop.w as i32,
                        height: phys_crop.h as i32,
                    },
                    window_rect: bw.window_rect,
                    extended_bounds: bw.extended_bounds,
                });
                let wgc_cfg = WgcRecordingConfig {
                    video_bitrate_bps: bitrate_bps,
                    encoder,
                    output_size,
                };

                let dev_name = display.device_name.clone();
                let ff_clone = ffmpeg_path.clone();
                let vring_clone = video_ring.clone();
                let stop_clone = stop_flag.clone();
                let start_res = tauri::async_runtime::spawn_blocking(move || {
                    start_wgc_replay_stream(
                        &dev_name,
                        wgc_crop,
                        wgc_window_target,
                        wgc_cfg,
                        &ff_clone,
                        vring_clone,
                        stop_clone,
                    )
                })
                .await;

                match start_res {
                    Ok(Ok(wgc_handle)) => {
                        // WGC startup can outlive a stop, settings change or navigation.
                        // Publish the session under the same lock used by stop_active.
                        let current = settings_store.get();
                        let (target, age, _, rect, _) = bridge.snapshot_target();
                        let same_target = target.is_some_and(|now| now.source == tc.source && now.url == tc.url)
                            && rect.is_some()
                            && age.is_some_and(|a| a <= Duration::from_secs(TARGET_STALE_SECS))
                            && bridge.snapshot_replay_state().0 != Some(false);
                        let manual_busy = app
                            .try_state::<crate::commands::AppState>()
                            .is_some_and(|s| s.recorder.is_in_progress());
                        let mut session = ActiveReplaySession {
                            source: tc.source,
                            url: tc.url.clone(),
                            frozen_since: None,
                            key: desired_key,
                            video_ring,
                            audio_ring,
                            stop_flag,
                            wgc_handle: Some(wgc_handle),
                            wasapi_handle: None,
                        };
                        let Ok(mut active) = mgr.active.lock() else {
                            session.freeze();
                            continue;
                        };
                        if !mgr.can_run(current.replay_enabled, bridge.hub().has_clients(), manual_busy)
                            || current.replay_seconds != settings.replay_seconds
                            || current.capture_resize != settings.capture_resize
                            || !same_target
                        {
                            session.freeze();
                            stability_gate.reset();
                            continue;
                        }
                        session.wasapi_handle = Some(start_wasapi_ring_loopback(
                            Some(bw.pid),
                            session.audio_ring.clone(),
                            session.stop_flag.clone(),
                        ));
                        *active = Some(session);
                        mgr.start_failed.store(false, Ordering::Relaxed);
                        last_rearm_sent = Instant::now();
                        bridge.hub().broadcast(&AppToExtensionMessage::ReplayFrames { active: true });
                        drop(active);
                        log_info(&format!(
                            "[replay] started background buffer ({out_w}x{out_h}, {replay_seconds}s, encoder={})",
                            encoder.name()
                        ));
                    }
                    Ok(Err(err)) => {
                        mgr.start_failed.store(true, Ordering::Relaxed);
                        log_warn(&format!("[replay] failed to start buffer: {err}"));
                    }
                    Err(err) => {
                        mgr.start_failed.store(true, Ordering::Relaxed);
                        log_warn(&format!("[replay] start task panicked: {err}"));
                    }
                }
            }
        });
    }

    /// Saves the last `settings.replay_seconds` from the in-memory ring buffers into the library
    /// without interrupting ongoing background buffering.
    pub fn trigger_save_replay(
        &self,
        app: AppHandle,
        db: ShioriDb,
        settings_store: SettingsStore,
        bridge: ExtensionBridge,
        ffmpeg_path: PathBuf,
    ) {
        if let Some(win) = app.get_webview_window("main") {
            if win.is_focused().unwrap_or(false) {
                return;
            }
        }
        let settings = settings_store.get();
        if !settings.replay_enabled {
            return;
        }
        if self
            .saving
            .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
            .is_err()
        {
            bridge.send_watching_notice(
                &app,
                "info",
                match settings.language {
                    Lang::Ja => "リプレイを保存中です。完了までお待ちください。",
                    Lang::En => "A replay is already being saved. Please wait.",
                },
                true,
            );
            return;
        }

        let busy = app
            .try_state::<crate::commands::AppState>()
            .map(|s| s.busy.begin(crate::system::busy::BusyTaskKind::ReplaySave));
        let mgr = self.clone();
        tauri::async_runtime::spawn(async move {
            let _busy = busy;
            struct SaveGuard(Arc<AtomicBool>);
            impl Drop for SaveGuard {
                fn drop(&mut self) {
                    self.0.store(false, Ordering::SeqCst);
                }
            }
            let _guard = SaveGuard(mgr.saving.clone());
            mgr.run_save_replay(app, db, settings_store, bridge, ffmpeg_path)
                .await;
        });
    }

    async fn run_save_replay(
        &self,
        app: AppHandle,
        db: ShioriDb,
        settings_store: SettingsStore,
        bridge: ExtensionBridge,
        ffmpeg_path: PathBuf,
    ) {
        let settings = settings_store.get();
        let lang = settings.language;
        let replay_seconds = settings.replay_seconds.clamp(5, 30) as u64;

        if let Some(ref custom_root) = settings.capture_root {
            if !PathBuf::from(custom_root).is_dir() {
                bridge.send_watching_notice(
                    &app,
                    "error",
                    match lang {
                        Lang::Ja => "保存先のフォルダに届きません。ドライブがつながっているか確認するか、設定 > データ で保存先を選び直してください。",
                        Lang::En => "Shiori cannot reach the folder it saves to. Check that the drive is connected, or choose another folder in Settings > Data.",
                    },
                    false,
                );
                return;
            }
        }

        let (play_start_ms, play_end_ms) = self
            .playback
            .lock()
            .map(|pb| pb.trim_bounds())
            .unwrap_or((None, None));
        let (tc_opt, _, _, _, _) = bridge.snapshot_target();
        let (snap_opt, audio_ring_opt, encoder) = {
            let Ok(g) = self.active.lock() else {
                return;
            };
            // The shortcut may arrive between watcher ticks, just after a navigation or minimize.
            match g.as_ref().filter(|sess| {
                sess.key.hwnd.is_none_or(is_window_usable)
                    && tc_opt.as_ref().is_some_and(|tc| {
                        let elapsed = sess.frozen_since.map(|t| t.elapsed()).unwrap_or_default();
                        sess.source == tc.source
                            && retain_paused_replay(elapsed, sess.url.as_deref(), tc.url.as_deref())
                    })
            }) {
                Some(sess) => (
                    sess.video_ring
                        .snapshot_last(replay_seconds, play_start_ms, play_end_ms),
                    Some(sess.audio_ring.clone()),
                    sess.key.encoder,
                ),
                None => (None, None, RecordingEncoder::Libvpx),
            }
        };

        let Some(snap) = snap_opt else {
            let failed = self.start_failed.load(Ordering::Relaxed) || !ffmpeg_path.is_file();
            let paused = bridge.snapshot_replay_state().0 == Some(false);
            let message = match (lang, failed, paused) {
                (Lang::Ja, true, _) => "リプレイの記録を開始できませんでした。動画を再生し直してください。",
                (Lang::En, true, _) => "Replay capture failed to start. Restart video playback.",
                (Lang::Ja, _, true) => "一時停止中に保存できる映像がありません。再生を再開してください。",
                (Lang::En, _, true) => "No paused footage available. Resume playback first.",
                (Lang::Ja, _, _) => "リプレイの準備中です。対応サイトで動画を数秒再生してください。",
                (Lang::En, _, _) => "Replay is not ready. Play a supported video for a few seconds.",
            };
            bridge.send_watching_notice(&app, "warning", message, true);
            return;
        };

        let (_, frame_dur_ms) = bridge.snapshot_replay_state();
        let source_frames: Vec<SourceFrame> = self
            .source_frames
            .lock()
            .map(|q| {
                q.iter()
                    .filter(|f| {
                        f.display_at >= snap.win_start_epoch_ms - 500.0
                            && f.display_at <= snap.win_end_epoch_ms + 500.0
                    })
                    .cloned()
                    .collect()
            })
            .unwrap_or_default();

        let active_capture_dir = db.paths.active_capture_dir(&settings);
        let notify_clip = settings.clip_notify;
        let ff = ffmpeg_path.clone();
        let db_save = db.clone();

        struct SavedReplay {
            verification: crate::db::ClipVerification,
            id: i64,
            final_path: PathBuf,
            thumb_path: Option<PathBuf>,
            drawn_at: Vec<f64>,
            signatures: Vec<Vec<u8>>,
            source_frames: Vec<SourceFrame>,
            table: Vec<crate::video::frames::StoredFrame>,
            duration_sec: f64,
            initial_missed: i32,
        }

        let registration_app = app.clone();
        let save_res = tauri::async_runtime::spawn_blocking(move || -> Result<SavedReplay, String> {
            let run_id = uuid::Uuid::new_v4();
            let temp_dir = std::env::temp_dir();
            let temp_mkv = temp_dir.join(format!("shiori-replay-{run_id}.mkv"));
            let temp_pcm = temp_dir.join(format!("shiori-replay-{run_id}.pcm"));
            let _temp_guard = super::TempFileGuard::new([temp_mkv.clone(), temp_pcm.clone()]);

            write_rebased_mkv(&temp_mkv, &snap.header, &snap.clusters)
                .map_err(|e| format!("Failed writing replay MKV: {e}"))?;

            let audio_res = audio_ring_opt.and_then(|ring| {
                ring.write_window_to_file(
                    snap.win_start_epoch_ms,
                    snap.win_end_epoch_ms,
                    &temp_pcm,
                )
            });

            let now_ms = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_millis() as i64)
                .unwrap_or(0);
            let ym = Local::now().format("%Y-%m").to_string();
            let sub_dir = active_capture_dir.join(ym);
            std::fs::create_dir_all(&sub_dir).map_err(|e| e.to_string())?;
            let filename = format!("cap_{now_ms}_{run_id}.{}", encoder.final_ext());
            let final_path = sub_dir.join(filename);

            let mut muxed = false;
            if let Some(ref a) = audio_res {
                if let Err(err) = mux_video_and_pcm_audio(&ff, &temp_mkv, &a.pcm_path, a.sample_rate, a.channels, &final_path) {
                    log_warn(&format!("[replay] audio mux failed: {err}"));
                    remux_video_only(&ff, &temp_mkv, &final_path)?;
                    super::notify_audio_fallback(&registration_app, lang);
                } else {
                    muxed = true;
                }
            } else {
                remux_video_only(&ff, &temp_mkv, &final_path)?;
                crate::system::window::emit_or_queue_notice(&registration_app, "warning", match lang {
                    Lang::Ja => "ブラウザ音声を取得できなかったため、リプレイは映像のみ保存しました。",
                    Lang::En => "Browser audio was unavailable. The replay was saved without sound.",
                }, true);
            }
            drop(_temp_guard);

            let thumb_path = thumb_path_for(&db_save.paths, &final_path, ".jpg");
            let thumb_ok = extract_video_thumb(&ff, &final_path, &thumb_path).is_ok();
            let thumb_str = if thumb_ok {
                Some(thumb_path.to_string_lossy().to_string())
            } else {
                None
            };

            let duration_sec = ((snap.win_end_epoch_ms - snap.win_start_epoch_ms) / 1000.0).max(0.1);
            let source_fps = fit_source_period_ms(&source_frames)
                .map(|p| 1000.0 / p)
                .or_else(|| frame_dur_ms.filter(|&d| d > 0.0).map(|d| 1000.0 / d));

            let matched = match_frames(&source_frames, &snap.drawn_at, None);
            let recorded_start_time = matched
                .as_ref()
                .and_then(|t| t.first())
                .map(|f| f.media_time)
                .filter(|t| t.is_finite() && *t >= 0.0)
                .or_else(|| {
                    tc_opt
                        .as_ref()
                        .and_then(|tc| tc.current_time)
                        .map(|t| (t - duration_sec).max(0.0))
                });
            let title_opt = tc_opt
                .as_ref()
                .map(|tc| tc.title.trim())
                .filter(|s| !s.is_empty());
            let url_opt = tc_opt.as_ref().and_then(|tc| tc.url.as_deref());

            let (id, verification) = db_save.register_verifying_clip(|| crate::capture::recovery::register(&registration_app, lang, &db_save,
                &final_path, now_ms, title_opt, recorded_start_time, url_opt,
                snap.width as i32, snap.height as i32, Some(duration_sec), source_fps,
                thumb_str.as_deref(), matched.as_deref()))?;

            let (table, initial_missed) = if let Some(table) = matched {
                let counts = count_frame_table(&table);
                (table, counts.uncaptured)
            } else {
                (Vec::new(), 0)
            };

            log_info(&format!(
                "[replay] saved id={id} {}x{} {duration_sec:.2}s ({} frames, source_frames={}, audio={})",
                snap.width,
                snap.height,
                snap.drawn_at.len(),
                source_frames.len(),
                muxed
            ));

            Ok(SavedReplay {
                verification,
                id,
                final_path,
                thumb_path: if thumb_ok { Some(thumb_path) } else { None },
                drawn_at: snap.drawn_at,
                signatures: snap.signatures,
                source_frames,
                table,
                duration_sec,
                initial_missed,
            })
        })
        .await;

        match finalize_outcome(save_res) {
            Ok(clip) => {
                let _ = app.emit(
                    "shiori://capture",
                    CaptureDoneEvent {
                        id: Some(clip.id),
                        image_path: clip.final_path.to_string_lossy().to_string(),
                    },
                );
                if let Some(ref thumb) = clip.thumb_path {
                    if let Some(state) = app.try_state::<crate::commands::AppState>() {
                        crate::capture::tagger::spawn_auto_tag(
                            app.clone(),
                            db.clone(),
                            state.tagger.clone(),
                            clip.id,
                            thumb.clone(),
                            false,
                        );
                    }
                }
                let secs = clip.duration_sec.round().max(1.0) as u64;
                let dur_str = format!("{}:{:02}", secs / 60, secs % 60);
                if !clip.table.is_empty() && !clip.source_frames.is_empty() {
                    if notify_clip {
                        bridge.send_browser_notice_pending(
                            "success",
                            format_replay_saved_checking(lang, &dur_str),
                            true,
                        );
                    }
                    let app_v = app.clone();
                    let db_v = db.clone();
                    let ff_v = ffmpeg_path.clone();
                    let bridge_v = bridge.clone();
                    tauri::async_runtime::spawn_blocking(move || {
                        let _verification = clip.verification;
                        let verified_missed = verify_clip_frames(
                            &app_v,
                            &db_v,
                            &ff_v,
                            clip.id,
                            &clip.final_path,
                            &clip.table,
                            Some(&clip.drawn_at),
                            Some(&clip.signatures),
                            &clip.source_frames,
                        );
                        if notify_clip {
                            let (missed, confirmed) = match verified_missed {
                                Some(m) => (m, true),
                                None => (clip.initial_missed, false),
                            };
                            bridge_v.send_browser_notice(
                                "success",
                                format_replay_saved_final(lang, &dur_str, missed, confirmed),
                            );
                        }
                    });
                } else if notify_clip {
                    bridge.send_browser_notice(
                        "success",
                        format_replay_saved_final(lang, &dur_str, clip.initial_missed, false),
                    );
                }
            }
            Err(err) => {
                log_error(&format!("[replay] save failed: {err}"));
                bridge.send_watching_notice(
                    &app,
                    "error",
                    match lang {
                        Lang::Ja => "リプレイの保存に失敗しました",
                        Lang::En => "Could not save the replay",
                    },
                    false,
                );
            }
        }
    }
}

fn format_replay_saved_checking(lang: Lang, duration: &str) -> String {
    match lang {
        Lang::Ja => format!("リプレイを保存しました（{duration}・撮り逃し 確認中）"),
        Lang::En => format!("Replay saved ({duration}, missed frames: checking)"),
    }
}

fn format_replay_saved_final(
    lang: Lang,
    duration: &str,
    missed: i32,
    confirmed: bool,
) -> String {
    if missed > 0 {
        match lang {
            Lang::Ja => format!("リプレイを保存しました（{duration}・撮り逃し {missed}コマ）"),
            Lang::En => format!("Replay saved ({duration}, missed frames: {missed})"),
        }
    } else if confirmed {
        match lang {
            Lang::Ja => format!("リプレイを保存しました（{duration}・撮り逃し なし）"),
            Lang::En => format!("Replay saved ({duration}, missed frames: none)"),
        }
    } else {
        match lang {
            Lang::Ja => format!("リプレイを保存しました（{duration}）"),
            Lang::En => format!("Replay saved ({duration})"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn silent_and_low_fps_replays_can_be_imported() {
        use crate::video::ffmpeg::get_video_meta;
        use crate::system::tasks::import_duration_error;
        let ff = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../app/resources/ffmpeg.exe");
        if !ff.exists() { return; }
        let tmp = tempfile::tempdir().unwrap();
        for (fps, frames) in [(12,439), (24,240)] {
            let encoded = std::process::Command::new(&ff).args([
                "-v","error","-f","lavfi","-i",&format!("testsrc2=size=128x96:rate={fps}"),
                "-frames:v",&frames.to_string(),"-fps_mode","passthrough","-enc_time_base","1/1000",
                "-c:v","libvpx","-deadline","realtime","-cpu-used","12","-g","10","-an","-f","matroska","pipe:1",
            ]).output().unwrap();
            assert!(encoded.status.success());
            let ring = VideoRingBuffer::new(30,128,96);
            for i in 0..frames {
                let ms = (i as f64 * 1000. / fps as f64).round() as u64;
                ring.record_drawn_frame(ms, 1700000000000. + ms as f64, vec![]);
            }
            ingest_matroska_stream(&encoded.stdout[..], &ring);
            let snap = ring.snapshot_last(30,None,None).unwrap();
            let raw = tmp.path().join("stream.webm");
            write_rebased_mkv(&raw, &snap.header, &snap.clusters).unwrap();
            let out = tmp.path().join("video.webm");
            remux_video_only(&ff, &raw, &out).unwrap();
            let pcm = tmp.path().join("audio.pcm");
            std::fs::write(&pcm, vec![0u8;48000*8]).unwrap();
            let mux = tmp.path().join("audio.webm");
            mux_video_and_pcm_audio(&ff,&raw,&pcm,48000,2,&mux).unwrap();
            for path in [&raw,&out,&mux] {
                let duration = get_video_meta(&ff,path).unwrap().duration;
                assert!(import_duration_error(duration,"test").is_none(), "{path:?} {duration:?}");
                assert!(duration.unwrap() >= if fps == 12 {29.} else {9.8});
            }
        }
    }

    #[test]
    fn library_copy_waits_for_replay_save_and_session_changes() {
        let manager = ReplayManager::default();
        assert!(!manager.recording_or_saving());
        manager.saving.store(true, Ordering::SeqCst);
        assert!(manager.recording_or_saving());
        manager.saving.store(false, Ordering::SeqCst);
        let changing = manager.active.lock().unwrap();
        assert!(manager.recording_or_saving());
        drop(changing);
        assert!(!manager.recording_or_saving());
    }

    #[test]
    fn replay_start_requires_a_live_extension_and_no_manual_recording() {
        let manager = ReplayManager::default();
        assert!(manager.can_run(true, true, false));
        assert!(!manager.can_run(false, true, false));
        assert!(!manager.can_run(true, false, false));
        assert!(!manager.can_run(true, true, true));
        manager.suspended.store(true, Ordering::SeqCst);
        assert!(!manager.can_run(true, true, false));
        manager.resume_after_recording();
        assert!(manager.can_run(true, true, false));
    }

    #[test]
    fn paused_replay_expires_and_never_crosses_urls() {
        let url = Some("https://example.org/video/1");
        let after_pause = Duration::from_secs(5);
        assert!(retain_paused_replay(after_pause, url, url));
        assert!(!retain_paused_replay(Duration::from_secs(30), url, url));
        assert!(!retain_paused_replay(after_pause, url, Some("https://example.org/video/2")));
        assert!(!retain_paused_replay(after_pause, url, None));
    }

    fn make_cluster_bytes(ts_ms: u64, keyframe: bool, payload_byte: u8) -> Vec<u8> {
        let mut body = Vec::new();
        // Fake CRC-32 element (0xBF, 4 bytes) to confirm parser strips it cleanly
        body.extend_from_slice(&[0xbf, 0x84, 0xde, 0xad, 0xbe, 0xef]);
        // Timestamp (0xE7)
        let ts_bytes = encode_ebml_uint(ts_ms);
        body.push(0xe7);
        body.push(0x80 | (ts_bytes.len() as u8));
        body.extend_from_slice(&ts_bytes);
        // SimpleBlock (0xA3): track=1 (0x81), rel_ts=0 (0x00, 0x00), flags, 4-byte payload
        let flags = if keyframe { 0x80 } else { 0x00 };
        let sb_payload = [0x81, 0x00, 0x00, flags, payload_byte, 1, 2, 3];
        body.push(0xa3);
        body.push(0x80 | (sb_payload.len() as u8));
        body.extend_from_slice(&sb_payload);

        let mut cluster = vec![0x1f, 0x43, 0xb6, 0x75];
        encode_ebml_vint(body.len() as u64, &mut cluster);
        cluster.extend_from_slice(&body);
        cluster
    }

    #[test]
    fn ingests_matroska_stream_slices_on_keyframe_and_rebases_to_zero() {
        // Minimal EBML header + Segment(unknown size) + Void header element + 30 clusters (keyframes every 10)
        let mut stream = Vec::new();
        stream.extend_from_slice(&[0x1a, 0x45, 0xdf, 0xa3, 0x84, 0x42, 0x86, 0x81, 0x01]);
        stream.extend_from_slice(&[0x18, 0x53, 0x80, 0x67, 0x01, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff]);
        stream.extend_from_slice(&[0xec, 0x82, 0x00, 0x00]); // Void inside Segment header

        let ring = VideoRingBuffer::new(10, 1280, 720);
        for i in 0..30u64 {
            let pts_ms = i * 500; // 0..14500ms
            let kf = i % 10 == 0; // keyframes at 0ms, 5000ms, 10000ms
            ring.record_drawn_frame(pts_ms, 1_700_000_000_000.0 + (pts_ms as f64), vec![1u8; 1024]);
            stream.extend_from_slice(&make_cluster_bytes(pts_ms, kf, i as u8));
        }

        ingest_matroska_stream(std::io::Cursor::new(&stream), &ring);

        // Request last 5 seconds (latest=14500ms -> want_start=9500ms -> should anchor on keyframe at 5000ms!)
        let snap = ring.snapshot_last(5, None, None).expect("snapshot");
        assert!(snap.clusters[0].is_keyframe);
        assert_eq!(snap.clusters[0].pts_ms, 5000);
        assert_eq!(snap.clusters.last().unwrap().pts_ms, 14500);
        assert_eq!(snap.clusters.len(), 20);
        assert_eq!(snap.drawn_at.len(), 20);
        assert_eq!(snap.win_start_epoch_ms, 1_700_000_005_000.0);
        assert_eq!(snap.win_end_epoch_ms, 1_700_000_014_500.0);

        // Rebase and re-parse to verify timestamps now start at exact 0ms..9500ms with no CRC element
        let tmp = tempfile::tempdir().unwrap();
        let out_mkv = tmp.path().join("rebased.mkv");
        write_rebased_mkv(&out_mkv, &snap.header, &snap.clusters).unwrap();
        let rebased_bytes = std::fs::read(&out_mkv).unwrap();
        let ring2 = VideoRingBuffer::new(10, 1280, 720);
        ingest_matroska_stream(std::io::Cursor::new(&rebased_bytes), &ring2);
        let g2 = ring2.inner.lock().unwrap();
        assert_eq!(g2.clusters.len(), 20);
        assert_eq!(g2.clusters.front().unwrap().pts_ms, 0);
        assert!(g2.clusters.front().unwrap().is_keyframe);
        assert_eq!(g2.clusters.back().unwrap().pts_ms, 9500);
    }

    #[test]
    fn replay_geometry_filter_rejects_tiny_previews_and_scrolled_slivers() {
        assert!(is_replay_geometry_valid(1280, 720, Some((1920, 1080))));
        assert!(is_replay_geometry_valid(480, 480, Some((480, 480))));
        assert!(!is_replay_geometry_valid(200, 150, Some((1920, 1080))));
        assert!(!is_replay_geometry_valid(1704, 148, Some((1920, 1080))));
        assert!(!is_replay_geometry_valid(1704, 220, Some((1920, 1080))));
    }

    #[test]
    fn geometry_stability_gate_debounces_scrolling_until_settled() {
        let mut gate = GeometryStabilityGate::default();
        let make_key = |y: u32| SessionKey {
            hwnd: Some(1),
            dev_name: "DISPLAY1".to_string(),
            crop: (100, y, 1280, 720),
            output_size: Some((1280, 720)),
            encoder: RecordingEncoder::H264Nvenc,
            replay_seconds: 15,
        };
        let t0 = Instant::now();
        let k1 = make_key(100);
        let k2 = make_key(140);
        assert!(!gate.is_settled(&k1, t0));
        assert!(!gate.is_settled(&k1, t0 + Duration::from_millis(600)));
        // Geometry shifts while scrolling -> timer resets
        assert!(!gate.is_settled(&k2, t0 + Duration::from_millis(1200)));
        assert!(!gate.is_settled(&k2, t0 + Duration::from_millis(1800)));
        // Stable for GEOMETRY_SETTLE_MS -> allowed to start
        assert!(gate.is_settled(&k2, t0 + Duration::from_millis(2400)));
    }

    #[test]
    fn snapshot_trims_paused_prefix_and_tail_but_keeps_held_frames_during_playback() {
        let mut stream = Vec::new();
        stream.extend_from_slice(&[0x1a, 0x45, 0xdf, 0xa3, 0x84, 0x42, 0x86, 0x81, 0x01]);
        stream.extend_from_slice(&[0x18, 0x53, 0x80, 0x67, 0x01, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff]);
        stream.extend_from_slice(&[0xec, 0x82, 0x00, 0x00]);

        // 150 frames at 100ms intervals (0..14900ms), keyframes every 10 frames (1000ms)
        let base_ep = 1_700_000_000_000.0;
        let ring = VideoRingBuffer::new(15, 1280, 720);
        for i in 0..150u64 {
            let pts_ms = i * 100;
            let kf = i % 10 == 0;
            ring.record_drawn_frame(pts_ms, base_ep + (pts_ms as f64), vec![7u8; 1024]);
            stream.extend_from_slice(&make_cluster_bytes(pts_ms, kf, (i % 255) as u8));
        }
        ingest_matroska_stream(std::io::Cursor::new(&stream), &ring);

        // 1. Paused 0..10s, resumed at 10s, saved at 14.9s -> trims the 10s paused prefix!
        let snap_head = ring
            .snapshot_last(15, Some(base_ep + 10_000.0), None)
            .expect("head-trimmed snapshot");
        assert_eq!(snap_head.clusters[0].pts_ms, 10_000);
        assert_eq!(snap_head.clusters.last().unwrap().pts_ms, 14_900);
        assert_eq!(snap_head.clusters.len(), 50);

        // 2. Played 0..12s, paused at 12s, saved at 14.9s -> trims the ~2.9s paused tail!
        let snap_tail = ring
            .snapshot_last(15, Some(base_ep), Some(base_ep + 12_000.0))
            .expect("tail-trimmed snapshot");
        assert_eq!(snap_tail.clusters[0].pts_ms, 0);
        assert!(snap_tail.clusters.last().unwrap().pts_ms <= 12_100);
        assert!(snap_tail.clusters.last().unwrap().pts_ms >= 12_000);

        // 3. Continuous playback with identical pixel signatures (anime still/held shot):
        // play_start is before the window, play_end is None -> preserves 100% of frames!
        let snap_still = ring
            .snapshot_last(15, Some(base_ep - 5_000.0), None)
            .expect("continuous playback snapshot");
        assert_eq!(snap_still.clusters.len(), 150);

        // A second playing tab reports just before save. Its timeline must
        // not reset the selected video's 15-second replay.
        let mut pb = PlaybackTimeline::default();
        let accepted = crate::browser::bridge::tests::alternating_tabs();
        assert_eq!(accepted.len(), 3);
        for (t, msg) in accepted {
            pb.on_target(&msg, base_ep + t as f64 * 1000.0);
        }
        let (start, end) = pb.trim_bounds();
        assert_eq!(ring.snapshot_last(15, start, end).unwrap().clusters.len(), 150);
    }

    #[test]
    fn playback_timeline_tracks_pause_resume_and_frozen_timecode_fallback() {
        let mut pb = PlaybackTimeline::default();
        // Explicit playing=false -> true -> false transitions
        pb.on_timecode(1000.0, Some(false), Some(10.0), Some("https://a"));
        assert!(pb.is_paused());
        pb.on_timecode(11_000.0, Some(true), Some(10.0), Some("https://a"));
        assert!(!pb.is_paused());
        assert_eq!(pb.trim_bounds(), (Some(11_000.0), None));
        // Held shot during playback keeps playing=true -> start timestamp does NOT move
        pb.on_timecode(14_000.0, Some(true), Some(13.0), Some("https://a"));
        assert_eq!(pb.trim_bounds(), (Some(11_000.0), None));
        // Pause sets end timestamp without losing continuous_play_start_ms
        pb.on_timecode(16_000.0, Some(false), Some(15.0), Some("https://a"));
        assert!(pb.is_paused());
        assert_eq!(pb.trim_bounds(), (Some(11_000.0), Some(16_000.0)));

        // Fallback mode (playing=None): frozen currentTime > 1.1s detects pause
        let mut fb = PlaybackTimeline::default();
        fb.on_timecode(1000.0, None, Some(5.0), Some("https://b"));
        fb.on_timecode(2000.0, None, Some(6.0), Some("https://b"));
        assert!(!fb.is_paused());
        fb.on_timecode(3000.0, None, Some(6.0), Some("https://b"));
        fb.on_timecode(4200.0, None, Some(6.0), Some("https://b"));
        assert!(fb.is_paused());
        assert_eq!(fb.trim_bounds(), (Some(1000.0), Some(3000.0)));
        // Resuming advances currentTime -> new play_start
        fb.on_timecode(12_000.0, None, Some(6.5), Some("https://b"));
        assert!(!fb.is_paused());
        assert_eq!(fb.trim_bounds(), (Some(12_000.0), None));
    }

    #[test]
    fn multi_frame_matroska_clusters_expand_every_simpleblock_for_drawn_at_and_signatures() {
        let mut stream = Vec::new();
        stream.extend_from_slice(&[0x1a, 0x45, 0xdf, 0xa3, 0x84, 0x42, 0x86, 0x81, 0x01]);
        stream.extend_from_slice(&[0x18, 0x53, 0x80, 0x67, 0x01, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff]);
        stream.extend_from_slice(&[0xec, 0x82, 0x00, 0x00]);

        let base_ep = 1_700_000_000_000.0;
        let ring = VideoRingBuffer::new(15, 1694, 952);
        // 5 Clusters, each containing 10 SimpleBlocks (50 frames total at 33ms spacing)
        for c_idx in 0..5u64 {
            let cluster_pts = c_idx * 330;
            let mut body = Vec::new();
            let ts_bytes = encode_ebml_uint(cluster_pts);
            body.push(0xe7);
            body.push(0x80 | (ts_bytes.len() as u8));
            body.extend_from_slice(&ts_bytes);
            for f in 0..10u64 {
                let rel_ms = (f * 33) as i16;
                let abs_pts = cluster_pts + (f * 33);
                ring.record_drawn_frame(
                    abs_pts,
                    base_ep + (abs_pts as f64),
                    vec![(c_idx * 10 + f) as u8; 1024],
                );
                let flags = if f == 0 { 0x80 } else { 0x00 };
                let [r_hi, r_lo] = rel_ms.to_be_bytes();
                let sb_payload = [0x81, r_hi, r_lo, flags, f as u8, 1, 2, 3];
                body.push(0xa3);
                body.push(0x80 | (sb_payload.len() as u8));
                body.extend_from_slice(&sb_payload);
            }
            let mut cluster = vec![0x1f, 0x43, 0xb6, 0x75];
            encode_ebml_vint(body.len() as u64, &mut cluster);
            cluster.extend_from_slice(&body);
            stream.extend_from_slice(&cluster);
        }

        ingest_matroska_stream(std::io::Cursor::new(&stream), &ring);
        let snap = ring.snapshot_last(15, None, None).expect("snapshot");
        assert_eq!(snap.clusters.len(), 5);
        assert_eq!(snap.drawn_at.len(), 50);
        assert_eq!(snap.signatures.len(), 50);
        assert_eq!(snap.win_start_epoch_ms, base_ep);
        assert_eq!(snap.win_end_epoch_ms, base_ep + (4 * 330 + 9 * 33) as f64);
    }

    #[test]
    fn active_replay_session_stop_sync_and_drop_release_handles_synchronously() {
        let stopped = Arc::new(AtomicBool::new(false));
        let stop_flag = Arc::new(AtomicBool::new(false));
        let stopped_clone = stopped.clone();
        let mut sess = ActiveReplaySession {
            source: TabSource { client: 1, tab: Some(1) },
            url: Some("https://example.com/v".into()),
            frozen_since: None,
            key: SessionKey {
                hwnd: None,
                dev_name: "DISPLAY1".into(),
                crop: (0, 0, 1280, 720),
                output_size: None,
                encoder: RecordingEncoder::Libvpx,
                replay_seconds: 15,
            },
            video_ring: VideoRingBuffer::new(15, 1280, 720),
            audio_ring: AudioRingBuffer::new(20),
            stop_flag: stop_flag.clone(),
            wgc_handle: Some(WgcReplayHandle::from_test_stop(
                Arc::new(AtomicBool::new(true)),
                move || {
                    stopped_clone.store(true, Ordering::SeqCst);
                },
            )),
            wasapi_handle: None,
        };
        sess.stop_sync();
        assert!(stop_flag.load(Ordering::SeqCst));
        assert!(stopped.load(Ordering::SeqCst));
        assert!(sess.wgc_handle.is_none());

        // Dropping an unstopped session also tears down synchronously.
        let dropped = Arc::new(AtomicBool::new(false));
        let dropped_clone = dropped.clone();
        {
            let _sess = ActiveReplaySession {
                source: TabSource { client: 1, tab: Some(2) },
                url: None,
                frozen_since: None,
                key: SessionKey {
                    hwnd: None,
                    dev_name: "DISPLAY1".into(),
                    crop: (0, 0, 1280, 720),
                    output_size: None,
                    encoder: RecordingEncoder::Libvpx,
                    replay_seconds: 15,
                },
                video_ring: VideoRingBuffer::new(15, 1280, 720),
                audio_ring: AudioRingBuffer::new(20),
                stop_flag: Arc::new(AtomicBool::new(false)),
                wgc_handle: Some(WgcReplayHandle::from_test_stop(
                    Arc::new(AtomicBool::new(true)),
                    move || {
                        dropped_clone.store(true, Ordering::SeqCst);
                    },
                )),
                wasapi_handle: None,
            };
        }
        assert!(dropped.load(Ordering::SeqCst));
    }
}
