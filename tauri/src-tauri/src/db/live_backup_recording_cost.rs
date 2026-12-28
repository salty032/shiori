// Opt-in only. Capture the synthetic window we create, never the desktop or audio.
use super::{exec, unwatched_library};
use crate::video::{ffmpeg, frames::video_bitrate_for};
use crate::win32::{display::PhysicalRect, wgc::*};
use std::path::Path;
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc, Mutex,
};
use std::time::{Duration, Instant};
use windows::Win32::{Graphics::Gdi::*, UI::WindowsAndMessaging::*};
use windows_core::w;

const W: i32 = 1920;
const H: i32 = 1080;
const FPS: usize = 30;
const COUNT: usize = 6 * FPS;

fn play(
    stop: Arc<AtomicBool>,
    ready: std::sync::mpsc::Sender<usize>,
    start: Arc<AtomicBool>,
) -> [bool; COUNT] {
    let mut rendered = [false; COUNT];
    let mut info = BITMAPINFO::default();
    info.bmiHeader.biSize = std::mem::size_of::<BITMAPINFOHEADER>() as u32;
    info.bmiHeader.biWidth = W;
    info.bmiHeader.biHeight = -H;
    info.bmiHeader.biPlanes = 1;
    info.bmiHeader.biBitCount = 32;
    let mut pixels = vec![0u32; (W * H) as usize];
    // A non-activating window at the bottom of the stack keeps user windows untouched.
    unsafe {
        let hwnd = CreateWindowExW(
            WS_EX_NOACTIVATE,
            w!("STATIC"),
            w!("Shiori recording test"),
            WS_POPUP,
            0,
            0,
            W,
            H,
            None,
            None,
            None,
            None,
        )
        .unwrap();
        SetWindowPos(
            hwnd,
            Some(HWND_BOTTOM),
            0,
            0,
            W,
            H,
            SWP_NOACTIVATE | SWP_SHOWWINDOW,
        )
        .unwrap();
        let dc = GetDC(Some(hwnd));
        ready.send(hwnd.0 as usize).unwrap();
        let mut msg = MSG::default();
        let mut epoch = None;
        let mut tick = 0;
        while !stop.load(Ordering::Relaxed) {
            while PeekMessageW(&mut msg, Some(hwnd), 0, 0, PM_REMOVE).as_bool() {
                DispatchMessageW(&msg);
            }
            let t = if start.load(Ordering::Acquire) {
                epoch
                    .get_or_insert_with(Instant::now)
                    .elapsed()
                    .as_secs_f64()
            } else {
                0.0
            };
            let id = (t * FPS as f64) as usize;
            if id > COUNT + 10 {
                break;
            }
            // 8 wide bars encode a unique source frame number in the 32x32 signature.
            let line = &mut pixels[..W as usize];
            for bit in 0..8 {
                let x = bit * W as usize / 8;
                line[x..x + W as usize / 8].fill(if id & (1 << bit) != 0 { 0xffffff } else { 0 });
            }
            for y in 1..H as usize / 8 {
                pixels.copy_within(0..W as usize, y * W as usize);
            }
            for (y, row) in pixels
                .chunks_exact_mut(W as usize)
                .enumerate()
                .skip(H as usize / 8)
            {
                let x = (tick * 11 + y / 2) % (W as usize - 240);
                row.fill(0x243040);
                row[x..x + 240].fill(0x8090a0);
            }
            assert_ne!(
                SetDIBitsToDevice(
                    dc,
                    0,
                    0,
                    W as u32,
                    H as u32,
                    0,
                    0,
                    0,
                    H as u32,
                    pixels.as_ptr().cast(),
                    &info,
                    DIB_RGB_COLORS
                ),
                0
            );
            if (1..=COUNT).contains(&id) {
                rendered[id - 1] = true;
            }
            tick += 1;
            std::thread::sleep(Duration::from_millis(12));
        }
        ReleaseDC(Some(hwnd), dc);
        let _ = DestroyWindow(hwnd);
    }
    rendered
}

#[test]
#[ignore = "Windows WGC + FFmpeg measurement; creates a synthetic test window"]
fn recording_with_live_copy() {
    let ff = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../app/resources/ffmpeg.exe");
    let encoder = if std::env::var_os("SHIORI_BENCH_VP8").is_some() {
        ffmpeg::RecordingEncoder::Libvpx
    } else {
        ffmpeg::detect_recording_encoder(&ff)
    };
    #[derive(Clone, Copy, Debug, PartialEq)]
    enum Mode { Off, Delta, Deferred, Forced }
    use Mode::*;
    let modes: &[Mode] = if std::env::var_os("SHIORI_BENCH_FORCE_COPY").is_some() {
        &[Off, Forced, Forced, Off, Forced, Off, Off, Forced]
    } else {
        &[Off, Delta, Deferred, Delta, Deferred, Off, Deferred, Off, Delta]
    };
    for (trial, &mode) in modes.iter().enumerate() {
        let (tmp, db) = unwatched_library(10_000);
        exec(&db, "INSERT OR REPLACE INTO video_frames(image_id,data) SELECT id,zeroblob(8000) FROM images");
        if mode != Off {
            db.watch_changes().unwrap();
        }
        if mode == Delta {
            db.start_live_copy().unwrap();
        }
        let deferred_db = db.clone();
        let stop = Arc::new(AtomicBool::new(false));
        let start = Arc::new(AtomicBool::new(false));
        let (tx, rx) = std::sync::mpsc::channel();
        let window = {
            let (s, a) = (stop.clone(), start.clone());
            std::thread::spawn(move || play(s, tx, a))
        };
        let hwnd = rx.recv_timeout(Duration::from_secs(10)).unwrap();
        let rect = PhysicalRect {
            x: 0,
            y: 0,
            width: W,
            height: H,
        };
        let target = WgcWindowTarget {
            hwnd,
            video_screen_rect: rect,
            window_rect: rect,
            extended_bounds: rect,
        };
        let crop = WgcCrop {
            x: 0,
            y: 0,
            width: W as u32,
            height: H as u32,
        };
        let cfg = WgcRecordingConfig {
            encoder,
            video_bitrate_bps: video_bitrate_for(60.0, Some(FPS as f64)),
            output_size: None,
        };
        let path = tmp.path().join(format!("clip.{}", encoder.temp_ext()));
        let started = Arc::new(AtomicBool::new(false));
        let worker = {
            let (s, running) = (stop.clone(), started.clone());
            std::thread::spawn(move || {
                let limit = Instant::now() + Duration::from_secs(8);
                while !running.load(Ordering::Relaxed)
                    && !s.load(Ordering::Relaxed)
                    && Instant::now() < limit
                {
                    std::thread::sleep(Duration::from_millis(10));
                }
                if !running.load(Ordering::Relaxed) {
                    s.store(true, Ordering::Relaxed);
                    return;
                }
                std::thread::sleep(Duration::from_millis(500));
                start.store(true, Ordering::Release);
                let t = Instant::now();
                let mut copy_ms = 0;
                let mut flush_ms = Vec::new();
                for i in 1..=5 {
                    std::thread::sleep(Duration::from_secs(i).saturating_sub(t.elapsed()));
                    if i == 1 && mode == Forced {
                        let now = Instant::now();
                        db.start_live_copy().unwrap();
                        copy_ms = now.elapsed().as_millis();
                    }
                    exec(&db, "UPDATE images SET memo = memo || 'x' WHERE id = 7");
                    if matches!(mode, Delta | Forced) {
                        let now = Instant::now();
                        db.flush_live_copy().unwrap();
                        flush_ms.push(now.elapsed().as_micros());
                    }
                }
                std::thread::sleep(Duration::from_millis(6200).saturating_sub(t.elapsed()));
                s.store(true, Ordering::Relaxed);
                println!("trial={trial} mode={mode:?} copy_ms={copy_ms} flush_us={flush_ms:?}");
            })
        };
        let finalized = Arc::new(AtomicBool::new(false));
        let deferred = (mode == Deferred).then(|| {
            let running = started.clone();
            let finished = finalized.clone();
            std::thread::spawn(move || {
                while !running.load(Ordering::Acquire) && !finished.load(Ordering::Acquire) {
                    std::thread::sleep(Duration::from_millis(10));
                }
                std::thread::sleep(Duration::from_secs(1));
                let polls = std::cell::Cell::new(0);
                deferred_db.copy_between_recordings(|| {
                    if finished.load(Ordering::Acquire) {
                        return false;
                    }
                    polls.set(polls.get() + 1);
                    true
                }).unwrap();
                assert!(finished.load(Ordering::Acquire) && polls.get() > 0);
                deferred_db.flush_live_copy().unwrap();
                println!("trial={trial} deferred_polls={}", polls.get());
            })
        });
        let result = run_wgc_recording(
            "",
            crop,
            Some(target),
            cfg,
            &ff,
            path.clone(),
            Arc::new(Mutex::new(WgcGateState {
                armed: true,
                ..Default::default()
            })),
            Default::default(),
            Default::default(),
            started,
            Default::default(),
            stop.clone(),
        );
        finalized.store(true, Ordering::Release);
        stop.store(true, Ordering::Relaxed);
        let rendered = window.join().unwrap();
        worker.join().unwrap();
        if let Some(copy) = deferred {
            copy.join().unwrap();
        }
        let result = result.unwrap();
        let decoded = ffmpeg::get_frame_signatures(&ff, &path).unwrap();
        let mut seen = [false; COUNT];
        for sig in &decoded.signatures {
            let id = (0..8).fold(0, |id, bit| {
                id | (usize::from(sig[32 + bit * 4 + 2] > 127) << bit)
            });
            if (1..=COUNT).contains(&id) {
                seen[id - 1] = true;
            }
        }
        let skipped: Vec<_> = (1..=COUNT).filter(|&i| !rendered[i - 1]).collect();
        let missing: Vec<_> = (1..=COUNT)
            .filter(|&i| rendered[i - 1] && !seen[i - 1])
            .collect();
        let mut gaps: Vec<_> = result.drawn_at.windows(2).map(|w| w[1] - w[0]).collect();
        gaps.sort_by(f64::total_cmp);
        assert!(!gaps.is_empty());
        println!("trial={trial} mode={mode:?} encoder={} decoded={} drawn={} p99_ms={:.1} max_ms={:.1} skipped={skipped:?} missing={missing:?}",
            encoder.name(), decoded.signatures.len(), result.drawn_at.len(), gaps[gaps.len()*99/100], gaps.last().unwrap());
        assert_eq!(decoded.signatures.len(), result.drawn_at.len());
        assert!(
            skipped.len() + missing.len() < COUNT / 2,
            "test pattern was not captured"
        );
    }
}
