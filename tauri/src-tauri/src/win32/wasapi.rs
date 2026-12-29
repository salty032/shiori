use std::collections::VecDeque;
use std::fs::File;
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::system::diag_log::log_info;

#[derive(Debug, Clone)]
pub struct WasapiRecordingResult {
    pub pcm_path: PathBuf,
    pub sample_rate: u32,
    pub channels: u16,
    pub total_bytes: u64,
    pub interrupted: bool,
}

#[derive(Debug, Clone)]
struct AudioChunk {
    start_ms: f64,
    end_ms: f64,
    pcm_f32: Vec<u8>,
}

#[derive(Debug, Default)]
struct AudioRingInner {
    sample_rate: u32,
    channels: u16,
    max_ms: f64,
    chunks: VecDeque<AudioChunk>,
    interruptions: VecDeque<(f64, Option<f64>)>,
}

/// Bounded in-memory ring buffer of 32-bit float interleaved PCM chunks tagged with epoch ms,
/// enabling zero-disk-write audio retention for the Replay Buffer.
#[derive(Clone)]
pub struct AudioRingBuffer {
    paused: Arc<AtomicBool>,
    inner: Arc<Mutex<AudioRingInner>>,
}

impl AudioRingBuffer {
    pub fn new(max_seconds: u64) -> Self {
        Self {
            paused: Arc::default(),
            inner: Arc::new(Mutex::new(AudioRingInner {
                sample_rate: 0,
                channels: 0,
                max_ms: (max_seconds.max(5) as f64) * 1000.0,
                chunks: VecDeque::with_capacity(2048),
                interruptions: VecDeque::new(),
            })),
        }
    }

    pub(crate) fn with_pause(mut self, paused: Arc<AtomicBool>) -> Self {
        self.paused = paused;
        self
    }

    pub fn set_format(&self, sample_rate: u32, channels: u16) {
        if let Ok(mut g) = self.inner.lock() {
            g.sample_rate = sample_rate;
            g.channels = channels;
        }
    }

    // A silent or paused player is not a failed audio device. Only mark explicit
    // WASAPI failures, ending the gap at the first packet after reconnection.
    fn interrupt(&self, at: f64) {
        if let Ok(mut g) = self.inner.lock() {
            if !matches!(g.interruptions.back(), Some((_, None))) {
                g.interruptions.push_back((at, None));
            }
        }
    }

    pub fn push_chunk(&self, end_ms: f64, frames_read: u32, pcm_f32: Vec<u8>) {
        if self.paused.load(Ordering::Acquire) || frames_read == 0 || pcm_f32.is_empty() {
            return;
        }
        if let Ok(mut g) = self.inner.lock() {
            if g.sample_rate == 0 || g.channels == 0 {
                return;
            }
            let dur_ms = (f64::from(frames_read) * 1000.0) / f64::from(g.sample_rate);
            let start_ms = end_ms - dur_ms;
            if let Some((start, end @ None)) = g.interruptions.back_mut() {
                *end = Some(start_ms.max(*start));
            }
            g.chunks.push_back(AudioChunk {
                start_ms,
                end_ms,
                pcm_f32,
            });
            let cutoff = end_ms - g.max_ms;
            while matches!(g.interruptions.front(), Some((_, Some(end))) if *end < cutoff) {
                g.interruptions.pop_front();
            }
            while let Some(front) = g.chunks.front() {
                if front.end_ms < cutoff {
                    g.chunks.pop_front();
                } else {
                    break;
                }
            }
        }
    }

    /// Writes the PCM audio covering `[win_start_ms, win_end_ms]` (epoch ms) to `pcm_path`.
    pub fn write_window_to_file(
        &self,
        win_start_ms: f64,
        win_end_ms: f64,
        pcm_path: &Path,
    ) -> Option<WasapiRecordingResult> {
        if !(win_end_ms > win_start_ms) {
            return None;
        }
        let (sample_rate, channels, snapshot, interrupted) = {
            let g = self.inner.lock().ok()?;
            if g.sample_rate == 0 || g.channels == 0 || g.chunks.is_empty() {
                return None;
            }
            let matching: Vec<AudioChunk> = g
                .chunks
                .iter()
                .filter(|c| c.end_ms > win_start_ms && c.start_ms < win_end_ms)
                .cloned()
                .collect();
            let interrupted = g.interruptions.iter().any(|(start, end)| {
                *start < win_end_ms && end.is_none_or(|end| end > win_start_ms)
            });
            (g.sample_rate, g.channels, matching, interrupted)
        };
        if snapshot.is_empty() {
            return None;
        }

        let bytes_per_frame = usize::from(channels) * 4;
        if bytes_per_frame == 0 {
            return None;
        }
        let file = File::create(pcm_path).ok()?;
        let mut writer = BufWriter::with_capacity(64 * 1024, file);
        let rate = f64::from(sample_rate);
        let frames = ((win_end_ms - win_start_ms) * rate / 1000.0).round() as usize;
        let mut cursor = 0usize;
        let silence = [0u8; 16384];
        // Packet times are sampled when WASAPI is polled. Ignore small scheduling
        // jitter, but preserve real gaps instead of moving later sounds earlier.
        let jitter = (sample_rate / 50) as usize;
        for chunk in &snapshot {
            let start = ((chunk.start_ms - win_start_ms) * rate / 1000.0).round() as isize;
            let target = (start.max(0) as usize).min(frames);
            let mut skip = (-start.min(0)) as usize;
            if cursor == 0 || target.abs_diff(cursor) > jitter {
                if target > cursor {
                    let mut left = (target - cursor) * bytes_per_frame;
                    while left > 0 {
                        let n = left.min(silence.len());
                        writer.write_all(&silence[..n]).ok()?;
                        left -= n;
                    }
                    cursor = target;
                } else {
                    skip += cursor - target;
                }
            }
            let n = (chunk.pcm_f32.len() / bytes_per_frame).saturating_sub(skip).min(frames - cursor);
            if n > 0 {
                writer.write_all(&chunk.pcm_f32[skip * bytes_per_frame..(skip + n) * bytes_per_frame]).ok()?;
                cursor += n;
            }
        }
        writer.flush().ok()?;
        let total_bytes = (cursor * bytes_per_frame) as u64;
        if total_bytes == 0 { return None; }
        Some(WasapiRecordingResult {
            pcm_path: pcm_path.to_path_buf(),
            interrupted,
            sample_rate,
            channels,
            total_bytes,
        })
    }
}

pub struct WasapiRingHandle {
    join: JoinHandle<()>,
}

impl WasapiRingHandle {
    pub fn finish(self) {
        let _ = self.join.join();
    }
}

#[cfg(windows)]
pub fn start_wasapi_ring_loopback(
    target_pid: Option<u32>,
    ring: AudioRingBuffer,
    stop_flag: Arc<AtomicBool>,
) -> WasapiRingHandle {
    let join = thread::spawn(move || {
        capture_loopback_ring_thread(target_pid, ring, stop_flag);
    });
    WasapiRingHandle { join }
}

#[cfg(not(windows))]
pub fn start_wasapi_ring_loopback(
    _target_pid: Option<u32>,
    _ring: AudioRingBuffer,
    _stop_flag: Arc<AtomicBool>,
) -> WasapiRingHandle {
    WasapiRingHandle {
        join: thread::spawn(|| {}),
    }
}

pub struct WasapiHandle {
    join: JoinHandle<Option<WasapiRecordingResult>>,
}

impl WasapiHandle {
    pub fn finish(self) -> Option<WasapiRecordingResult> {
        self.join.join().ok().flatten()
    }
}

/// Starts capturing Windows loopback audio as 32-bit float interleaved PCM into `pcm_path`
/// until `stop_flag` is set.
///
/// Only capture the selected browser process tree. Never substitute desktop audio.
#[cfg(windows)]
pub fn start_wasapi_loopback(
    pcm_path: PathBuf,
    target_pid: Option<u32>,
    recording_started: Arc<AtomicBool>,
    stop_flag: Arc<AtomicBool>,
    init_failed: Arc<AtomicBool>,
) -> WasapiHandle {
    let join = thread::spawn(move || {
        capture_loopback_thread(pcm_path, target_pid, recording_started, stop_flag, init_failed)
    });
    WasapiHandle { join }
}

#[cfg(not(windows))]
pub fn start_wasapi_loopback(
    _pcm_path: PathBuf,
    _target_pid: Option<u32>,
    _recording_started: Arc<AtomicBool>,
    _stop_flag: Arc<AtomicBool>,
    init_failed: Arc<AtomicBool>,
) -> WasapiHandle {
    init_failed.store(true, Ordering::SeqCst);
    WasapiHandle {
        join: thread::spawn(|| None),
    }
}

#[cfg(windows)]
const WAVE_FORMAT_IEEE_FLOAT: u16 = 3;

#[cfg(windows)]
struct ComGuard(bool);
#[cfg(windows)]
impl Drop for ComGuard {
    fn drop(&mut self) {
        if self.0 {
            unsafe {
                windows::Win32::System::Com::CoUninitialize();
            }
        }
    }
}

#[cfg(windows)]
unsafe fn open_process_loopback_client(
    target_pid: u32,
) -> Result<(windows::Win32::Media::Audio::IAudioClient, u32, u16), String> {
    use std::mem::{size_of, ManuallyDrop};
    use std::sync::{Condvar, Mutex};
    use windows::Win32::Media::Audio::{
        ActivateAudioInterfaceAsync, IActivateAudioInterfaceAsyncOperation,
        IActivateAudioInterfaceCompletionHandler, IActivateAudioInterfaceCompletionHandler_Impl,
        IAudioClient, AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM,
        AUDCLNT_STREAMFLAGS_LOOPBACK, AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY,
        AUDIOCLIENT_ACTIVATION_PARAMS, AUDIOCLIENT_ACTIVATION_PARAMS_0,
        AUDIOCLIENT_ACTIVATION_TYPE_PROCESS_LOOPBACK, AUDIOCLIENT_PROCESS_LOOPBACK_PARAMS,
        PROCESS_LOOPBACK_MODE_INCLUDE_TARGET_PROCESS_TREE, VIRTUAL_AUDIO_DEVICE_PROCESS_LOOPBACK,
        WAVEFORMATEX,
    };
    use windows::Win32::System::Com::StructuredStorage::{
        PROPVARIANT, PROPVARIANT_0, PROPVARIANT_0_0, PROPVARIANT_0_0_0,
    };
    use windows::Win32::System::Com::{IAgileObject, IAgileObject_Impl, BLOB};
    use windows::Win32::System::Variant::VT_BLOB;
    use windows_core::{implement, Interface, Ref, HRESULT};

    type ActivationSlot = Arc<(Mutex<Option<windows_core::Result<IAudioClient>>>, Condvar)>;

    #[implement(IActivateAudioInterfaceCompletionHandler, IAgileObject)]
    struct CompletionHandler {
        slot: ActivationSlot,
    }

    impl IAgileObject_Impl for CompletionHandler_Impl {}

    impl IActivateAudioInterfaceCompletionHandler_Impl for CompletionHandler_Impl {
        fn ActivateCompleted(
            &self,
            activateoperation: Ref<'_, IActivateAudioInterfaceAsyncOperation>,
        ) -> windows_core::Result<()> {
            let outcome = match activateoperation.as_ref() {
                Some(op) => {
                    let mut hr = HRESULT(0);
                    let mut iface = None;
                    unsafe {
                        match op.GetActivateResult(&mut hr, &mut iface) {
                            Ok(()) => {
                                if hr.is_ok() {
                                    match iface {
                                        Some(unk) => unk.cast::<IAudioClient>(),
                                        None => Err(windows_core::Error::from_hresult(
                                            windows::Win32::Foundation::E_POINTER,
                                        )),
                                    }
                                } else {
                                    Err(windows_core::Error::from_hresult(hr))
                                }
                            }
                            Err(e) => Err(e),
                        }
                    }
                }
                None => Err(windows_core::Error::from_hresult(
                    windows::Win32::Foundation::E_POINTER,
                )),
            };

            let (lock, cvar) = &*self.slot;
            if let Ok(mut guard) = lock.lock() {
                *guard = Some(outcome);
                cvar.notify_all();
            }
            Ok(())
        }
    }

    let mut params = AUDIOCLIENT_ACTIVATION_PARAMS {
        ActivationType: AUDIOCLIENT_ACTIVATION_TYPE_PROCESS_LOOPBACK,
        Anonymous: AUDIOCLIENT_ACTIVATION_PARAMS_0 {
            ProcessLoopbackParams: AUDIOCLIENT_PROCESS_LOOPBACK_PARAMS {
                TargetProcessId: target_pid,
                ProcessLoopbackMode: PROCESS_LOOPBACK_MODE_INCLUDE_TARGET_PROCESS_TREE,
            },
        },
    };

    // Wrap in ManuallyDrop so Drop never invokes PropVariantClear/CoTaskMemFree on stack `params`.
    let prop = ManuallyDrop::new(PROPVARIANT {
        Anonymous: PROPVARIANT_0 {
            Anonymous: ManuallyDrop::new(PROPVARIANT_0_0 {
                vt: VT_BLOB,
                wReserved1: 0,
                wReserved2: 0,
                wReserved3: 0,
                Anonymous: PROPVARIANT_0_0_0 {
                    blob: BLOB {
                        cbSize: size_of::<AUDIOCLIENT_ACTIVATION_PARAMS>() as u32,
                        pBlobData: (&mut params as *mut AUDIOCLIENT_ACTIVATION_PARAMS).cast::<u8>(),
                    },
                },
            }),
        },
    });

    let slot: ActivationSlot = Arc::new((Mutex::new(None), Condvar::new()));
    let handler: IActivateAudioInterfaceCompletionHandler = CompletionHandler {
        slot: slot.clone(),
    }
    .into();

    let _op = ActivateAudioInterfaceAsync(
        VIRTUAL_AUDIO_DEVICE_PROCESS_LOOPBACK,
        &IAudioClient::IID,
        Some(&*prop),
        &handler,
    )
    .map_err(|e| format!("ActivateAudioInterfaceAsync failed: {e}"))?;

    let (lock, cvar) = &*slot;
    let mut guard = lock
        .lock()
        .map_err(|_| "process loopback lock poisoned".to_string())?;
    let wait_deadline = std::time::Instant::now() + Duration::from_secs(2);
    while guard.is_none() {
        let now = std::time::Instant::now();
        if now >= wait_deadline {
            return Err("process loopback activation timed out".to_string());
        }
        let (next_guard, res) = cvar
            .wait_timeout(guard, wait_deadline - now)
            .map_err(|_| "process loopback wait failed".to_string())?;
        guard = next_guard;
        if res.timed_out() && guard.is_none() {
            return Err("process loopback activation timed out".to_string());
        }
    }
    let audio_client = guard
        .take()
        .ok_or_else(|| "process loopback missing result".to_string())?
        .map_err(|e| format!("process loopback activation error: {e}"))?;

    // Process loopback clients do not implement GetMixFormat(); request standard 48kHz stereo f32
    // with AUTOCONVERTPCM + SRC_DEFAULT_QUALITY.
    let sample_rate: u32 = 48_000;
    let channels: u16 = 2;
    let wfex = WAVEFORMATEX {
        wFormatTag: WAVE_FORMAT_IEEE_FLOAT,
        nChannels: channels,
        nSamplesPerSec: sample_rate,
        nAvgBytesPerSec: sample_rate * u32::from(channels) * 4,
        nBlockAlign: channels * 4,
        wBitsPerSample: 32,
        cbSize: 0,
    };

    audio_client
        .Initialize(
            AUDCLNT_SHAREMODE_SHARED,
            AUDCLNT_STREAMFLAGS_LOOPBACK
                | AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM
                | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY,
            1_000_000, // 100ms buffer
            0,
            &wfex,
            None,
        )
        .map_err(|e| format!("process loopback Initialize failed: {e}"))?;

    Ok((audio_client, sample_rate, channels))
}

#[cfg(windows)]
unsafe fn open_browser_audio(pid: Option<u32>) -> Result<(windows::Win32::Media::Audio::IAudioClient, u32, u16), String> {
    let pid = pid.filter(|p| *p != 0).ok_or("No browser process")?;
    open_process_loopback_client(pid)
}

#[cfg(windows)]
fn capture_loopback_thread(
    pcm_path: PathBuf,
    target_pid: Option<u32>,
    recording_started: Arc<AtomicBool>,
    stop_flag: Arc<AtomicBool>,
    init_failed: Arc<AtomicBool>,
) -> Option<WasapiRecordingResult> {
    use windows::Win32::Media::Audio::{IAudioCaptureClient, AUDCLNT_BUFFERFLAGS_SILENT};
    use windows::Win32::System::Com::{CoInitializeEx, COINIT_MULTITHREADED};

    unsafe {
        let hr = CoInitializeEx(None, COINIT_MULTITHREADED);
        let _com = ComGuard(hr.is_ok());

        let opened = open_browser_audio(target_pid);

        let (audio_client, sample_rate, channels) = match opened {
            Ok(v) => v,
            Err(err) => {
                log_info(&format!("[wasapi] loopback init failed: {err}"));
                init_failed.store(true, Ordering::SeqCst);
                return None;
            }
        };

        let capture_client: IAudioCaptureClient = match audio_client.GetService() {
            Ok(c) => c,
            Err(_) => {
                init_failed.store(true, Ordering::SeqCst);
                return None;
            }
        };
        let file = match File::create(&pcm_path) {
            Ok(f) => f,
            Err(_) => {
                init_failed.store(true, Ordering::SeqCst);
                return None;
            }
        };
        let mut writer = BufWriter::with_capacity(64 * 1024, file);
        let mut total_bytes: u64 = 0;
        let mut interrupted = false;

        if audio_client.Start().is_err() {
            init_failed.store(true, Ordering::SeqCst);
            return None;
        }

        let ch_usize = usize::from(channels);
        while !stop_flag.load(Ordering::Relaxed) {
            let mut packet_frames = match capture_client.GetNextPacketSize() {
                Ok(n) => n,
                Err(err) => {
                    log_info(&format!("[wasapi] loopback read failed: {err}"));
                    interrupted = true;
                    break;
                }
            };
            if packet_frames == 0 {
                thread::sleep(Duration::from_millis(5));
                continue;
            }

            let mut fatal_read_err = false;
            while packet_frames > 0 {
                let mut data_ptr: *mut u8 = std::ptr::null_mut();
                let mut frames_read: u32 = 0;
                let mut flags: u32 = 0;
                if let Err(err) = capture_client
                    .GetBuffer(&mut data_ptr, &mut frames_read, &mut flags, None, None)
                {
                    log_info(&format!("[wasapi] loopback GetBuffer failed: {err}"));
                    fatal_read_err = true;
                    break;
                }

                if recording_started.load(Ordering::Relaxed) {
                    let sample_count = (frames_read as usize) * ch_usize;
                    if (flags & (AUDCLNT_BUFFERFLAGS_SILENT.0 as u32)) != 0 || data_ptr.is_null() {
                        let zeros = vec![0u8; sample_count * 4];
                        if writer.write_all(&zeros).is_ok() {
                            total_bytes += zeros.len() as u64;
                        } else {
                            fatal_read_err = true;
                        }
                    } else {
                        let bytes = std::slice::from_raw_parts(data_ptr, sample_count * 4);
                        if writer.write_all(bytes).is_ok() {
                            total_bytes += bytes.len() as u64;
                        } else {
                            fatal_read_err = true;
                        }
                    }
                }

                let _ = capture_client.ReleaseBuffer(frames_read);
                if fatal_read_err {
                    break;
                }
                packet_frames = match capture_client.GetNextPacketSize() {
                    Ok(n) => n,
                    Err(err) => {
                        log_info(&format!("[wasapi] loopback packet check failed: {err}"));
                        fatal_read_err = true;
                        break;
                    }
                };
            }
            if fatal_read_err {
                interrupted = true;
                break;
            }
        }

        let _ = audio_client.Stop();
        if writer.flush().is_err() {
            interrupted = true;
        }
        if interrupted && total_bytes == 0 {
            init_failed.store(true, Ordering::SeqCst);
        }

        Some(WasapiRecordingResult {
            pcm_path,
            interrupted,
            sample_rate,
            channels,
            total_bytes,
        })
    }
}

#[cfg(windows)]
unsafe fn convert_packet_to_f32le(
    data_ptr: *const u8,
    frames_read: u32,
    channels: u16,
    flags: u32,
) -> Vec<u8> {
    use windows::Win32::Media::Audio::AUDCLNT_BUFFERFLAGS_SILENT;
    let sample_count = (frames_read as usize) * usize::from(channels);
    if (flags & (AUDCLNT_BUFFERFLAGS_SILENT.0 as u32)) != 0 || data_ptr.is_null() {
        return vec![0u8; sample_count * 4];
    }
    std::slice::from_raw_parts(data_ptr, sample_count * 4).to_vec()
}

#[cfg(windows)]
fn capture_loopback_ring_thread(
    target_pid: Option<u32>,
    ring: AudioRingBuffer,
    stop_flag: Arc<AtomicBool>,
) {
    use windows::Win32::Media::Audio::IAudioCaptureClient;
    use windows::Win32::System::Com::{CoInitializeEx, COINIT_MULTITHREADED};

    const MAX_REOPEN_ATTEMPTS: usize = 3;

    unsafe {
        let co_ok = CoInitializeEx(None, COINIT_MULTITHREADED).is_ok();
        let _com_guard = ComGuard(co_ok);

        let mut reopen_failures = 0usize;
        while !stop_flag.load(Ordering::Relaxed) {
            let (audio_client, sample_rate, channels) = match open_browser_audio(target_pid) {
                Ok(v) => v,
                Err(err) => {
                    log_info(&format!("[wasapi] replay loopback init failed: {err}"));
                    return;
                }
            };
            let capture_client = match audio_client.GetService::<IAudioCaptureClient>() {
                Ok(c) => c,
                Err(err) => {
                    log_info(&format!("[wasapi] replay GetService failed: {err}"));
                    return;
                }
            };
            ring.set_format(sample_rate, channels);
            if let Err(err) = audio_client.Start() {
                log_info(&format!("[wasapi] replay Start failed: {err}"));
                return;
            }

            let mut stream_lost = false;
            while !stop_flag.load(Ordering::Relaxed) {
                let mut packet_frames = match capture_client.GetNextPacketSize() {
                    Ok(n) => n,
                    Err(err) => {
                        log_info(&format!("[wasapi] replay loopback interrupted: {err}"));
                        stream_lost = true;
                        break;
                    }
                };
                if packet_frames == 0 {
                    thread::sleep(Duration::from_millis(8));
                    continue;
                }
                while packet_frames > 0 {
                    let mut data_ptr: *mut u8 = std::ptr::null_mut();
                    let mut frames_read: u32 = 0;
                    let mut flags: u32 = 0;
                    if let Err(err) = capture_client
                        .GetBuffer(&mut data_ptr, &mut frames_read, &mut flags, None, None)
                    {
                        log_info(&format!("[wasapi] replay GetBuffer interrupted: {err}"));
                        stream_lost = true;
                        break;
                    }
                    if frames_read > 0 && !ring.paused.load(Ordering::Acquire) {
                        reopen_failures = 0;
                        let now_ms = SystemTime::now()
                            .duration_since(UNIX_EPOCH)
                            .map(|d| d.as_secs_f64() * 1000.0)
                            .unwrap_or(0.0);
                        let pcm = convert_packet_to_f32le(data_ptr, frames_read, channels, flags);
                        ring.push_chunk(now_ms, frames_read, pcm);
                    }
                    let _ = capture_client.ReleaseBuffer(frames_read);
                    packet_frames = match capture_client.GetNextPacketSize() {
                        Ok(n) => n,
                        Err(err) => {
                            log_info(&format!("[wasapi] replay packet check interrupted: {err}"));
                            stream_lost = true;
                            break;
                        }
                    };
                }
                if stream_lost {
                    break;
                }
            }

            let _ = audio_client.Stop();
            drop(capture_client);
            drop(audio_client);

            if !stream_lost || stop_flag.load(Ordering::Relaxed) {
                break;
            }
            ring.interrupt(
                SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_secs_f64()
                    * 1000.,
            );
            reopen_failures += 1;
            if reopen_failures > MAX_REOPEN_ATTEMPTS {
                log_info("[wasapi] replay loopback stopped after repeated interruptions");
                break;
            }
            // Brief backoff before re-opening process loopback (e.g. audio output device switch).
            for _ in 0..10 {
                if stop_flag.load(Ordering::Relaxed) {
                    return;
                }
                thread::sleep(Duration::from_millis(50));
            }
        }
    }
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;

    #[test]
    fn no_browser_never_opens_desktop_audio() {
        assert!(unsafe { open_browser_audio(None) }.is_err());
        assert!(unsafe { open_browser_audio(Some(0)) }.is_err());
    }

    #[test]
    fn process_loopback_activates_and_captures_cleanly_on_modern_windows() {
        use windows::Win32::System::Com::{CoInitializeEx, COINIT_MULTITHREADED};
        unsafe {
            let hr = CoInitializeEx(None, COINIT_MULTITHREADED);
            let _com = ComGuard(hr.is_ok());
            // Target the current test process PID (valid live process); verifies COM agile handler,
            // PROPVARIANT blob layout, and IAudioClient::Initialize on Windows 10 20348+ / Win11.
            let res = open_process_loopback_client(std::process::id());
            if std::env::var_os("CI").is_some() && res.is_err() {
                // Headless GitHub Actions Windows VMs run without an active Windows Audio service.
                return;
            }
            assert!(
                res.is_ok(),
                "expected process loopback activation to succeed on Windows 10 20348+/11: {:?}",
                res.err()
            );
            let (client, rate, ch) = res.unwrap();
            assert_eq!(rate, 48_000);
            assert_eq!(ch, 2);
            let _ = client.Start();
            thread::sleep(Duration::from_millis(30));
            let _ = client.Stop();
        }
    }

    #[test]
    fn replay_pause_discards_browser_sound_without_shifting_resumed_audio() {
        let paused = Arc::new(AtomicBool::new(false));
        let ring = AudioRingBuffer::new(10).with_pause(paused.clone());
        ring.set_format(1000, 1);
        for i in 0..10 {
            paused.store((4..7).contains(&i), Ordering::Release);
            ring.push_chunk((i + 1) as f64 * 1000., 1000, vec![i + 1; 4000]);
        }
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("pause.pcm");
        ring.write_window_to_file(0., 10_000., &path).unwrap();
        let bytes = std::fs::read(path).unwrap();
        assert_eq!(bytes.len(), 40000);
        assert_eq!(bytes[15999], 4);
        assert!(bytes[16000..28000].iter().all(|b| *b == 0));
        assert_eq!(bytes[28000], 8);
    }

    #[test]
    fn replay_preserves_missing_packets_and_long_leading_silence() {
        let temp = tempfile::tempdir().unwrap();
        for leading_only in [false, true] {
            let ring = AudioRingBuffer::new(15);
            ring.set_format(48000, 2);
            for i in (0..10000).step_by(10) {
                if i < 6000 && (leading_only || (2000..4000).contains(&i)) { continue; }
                let sample = if i == 6000 { 1f32 } else { 0f32 };
                ring.push_chunk((i + 10) as f64, 480, sample.to_le_bytes().repeat(960));
            }
            let out = temp.path().join("test.pcm");
            let result = ring.write_window_to_file(0., 10000., &out).unwrap();
            assert_eq!(result.total_bytes, 48000 * 8 * 10);
            let bytes = std::fs::read(out).unwrap();
            assert_eq!(bytes.chunks_exact(8).position(|s| s[..4] == 1f32.to_le_bytes()), Some(48000 * 6));
        }
    }

    #[test]
    fn audio_ring_buffer_slices_exact_time_window_and_evicts_old_chunks() {
        let ring = AudioRingBuffer::new(5);
        ring.set_format(1000, 1); // 1000Hz mono -> 1 frame = 1ms = 4 bytes
        for sec in 0..8u32 {
            // 1000 frames = 1000ms per chunk, tagged with sample value = sec as f32
            let mut pcm = Vec::with_capacity(4000);
            for _ in 0..1000 {
                pcm.extend_from_slice(&(sec as f32).to_le_bytes());
            }
            ring.push_chunk(f64::from((sec + 1) * 1000), 1000, pcm);
        }
        let tmp = tempfile::tempdir().unwrap();
        let out = tmp.path().join("slice.pcm");
        // Extract [5500ms, 7500ms] -> 500ms of chunk 5 + 1000ms of chunk 6 + 500ms of chunk 7 = 2000 frames = 8000 bytes
        let res = ring
            .write_window_to_file(5500.0, 7500.0, &out)
            .expect("window slice");
        assert_eq!(res.sample_rate, 1000);
        assert_eq!(res.channels, 1);
        assert_eq!(res.total_bytes, 8000);
        let bytes = std::fs::read(&out).unwrap();
        assert_eq!(bytes.len(), 8000);
        assert_eq!(f32::from_le_bytes(bytes[0..4].try_into().unwrap()), 5.0);
        assert_eq!(f32::from_le_bytes(bytes[2000..2004].try_into().unwrap()), 6.0);
        assert_eq!(f32::from_le_bytes(bytes[7996..8000].try_into().unwrap()), 7.0);
    }
    #[test]
    fn replay_warns_only_for_windows_overlapping_device_loss() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("sample.pcm");
        let ring = AudioRingBuffer::new(10);
        ring.set_format(1000, 1);
        ring.push_chunk(1000., 1000, vec![1; 4000]);
        ring.interrupt(1000.);
        let interrupted = |from, to| {
            ring.write_window_to_file(from, to, &file)
                .unwrap()
                .interrupted
        };
        assert!(!interrupted(0., 1000.));
        assert!(interrupted(0., 1200.));
        ring.push_chunk(2400., 1000, vec![2; 4000]);
        assert!(interrupted(800., 2000.));
        assert!(!interrupted(1400., 2400.));
        ring.push_chunk(2800., 100, vec![2; 400]);
        assert!(!interrupted(1400., 2800.));
    }
}
