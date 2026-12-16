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
}

/// Bounded in-memory ring buffer of 32-bit float interleaved PCM chunks tagged with epoch ms,
/// enabling zero-disk-write audio retention for the Replay Buffer.
#[derive(Clone)]
pub struct AudioRingBuffer {
    inner: Arc<Mutex<AudioRingInner>>,
}

impl AudioRingBuffer {
    pub fn new(max_seconds: u64) -> Self {
        Self {
            inner: Arc::new(Mutex::new(AudioRingInner {
                sample_rate: 0,
                channels: 0,
                max_ms: (max_seconds.max(5) as f64) * 1000.0,
                chunks: VecDeque::with_capacity(2048),
            })),
        }
    }

    pub fn set_format(&self, sample_rate: u32, channels: u16) {
        if let Ok(mut g) = self.inner.lock() {
            g.sample_rate = sample_rate;
            g.channels = channels;
        }
    }

    pub fn push_chunk(&self, end_ms: f64, frames_read: u32, pcm_f32: Vec<u8>) {
        if frames_read == 0 || pcm_f32.is_empty() {
            return;
        }
        if let Ok(mut g) = self.inner.lock() {
            if g.sample_rate == 0 || g.channels == 0 {
                return;
            }
            let dur_ms = (f64::from(frames_read) * 1000.0) / f64::from(g.sample_rate);
            let start_ms = end_ms - dur_ms;
            g.chunks.push_back(AudioChunk {
                start_ms,
                end_ms,
                pcm_f32,
            });
            let cutoff = end_ms - g.max_ms;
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
        let (sample_rate, channels, snapshot) = {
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
            (g.sample_rate, g.channels, matching)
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
        let mut total_bytes: u64 = 0;

        // If audio started slightly after the video window start, pad leading silence so A/V stays aligned.
        let lead_gap_ms = snapshot[0].start_ms - win_start_ms;
        if lead_gap_ms > 20.0 && lead_gap_ms < 5000.0 {
            let pad_frames = ((lead_gap_ms / 1000.0) * f64::from(sample_rate)).round() as usize;
            let pad_bytes = pad_frames * bytes_per_frame;
            if pad_bytes > 0 {
                let zeros = vec![0u8; pad_bytes.min(4 * 1024 * 1024)];
                if writer.write_all(&zeros).is_ok() {
                    total_bytes += zeros.len() as u64;
                }
            }
        }

        for chunk in &snapshot {
            let total_frames = chunk.pcm_f32.len() / bytes_per_frame;
            if total_frames == 0 {
                continue;
            }
            let dur_ms = (chunk.end_ms - chunk.start_ms).max(0.001);
            let start_frame = if win_start_ms > chunk.start_ms {
                let frac = ((win_start_ms - chunk.start_ms) / dur_ms).clamp(0.0, 1.0);
                ((frac * (total_frames as f64)).floor() as usize).min(total_frames)
            } else {
                0
            };
            let end_frame = if win_end_ms < chunk.end_ms {
                let frac = ((win_end_ms - chunk.start_ms) / dur_ms).clamp(0.0, 1.0);
                ((frac * (total_frames as f64)).ceil() as usize).min(total_frames)
            } else {
                total_frames
            };
            if end_frame > start_frame {
                let slice = &chunk.pcm_f32[start_frame * bytes_per_frame..end_frame * bytes_per_frame];
                if writer.write_all(slice).is_ok() {
                    total_bytes += slice.len() as u64;
                }
            }
        }

        let _ = writer.flush();
        if total_bytes == 0 {
            let _ = std::fs::remove_file(pcm_path);
            return None;
        }
        Some(WasapiRecordingResult {
            pcm_path: pcm_path.to_path_buf(),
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
/// When `target_pid` is `Some(pid)`, attempts Windows 10 (Build 20348+) / Windows 11 WASAPI
/// process-tree loopback (`PROCESS_LOOPBACK_MODE_INCLUDE_TARGET_PROCESS_TREE`) so only the
/// browser's audio is recorded (excluding Discord, notifications, games, etc.). Automatically
/// falls back to default system-wide loopback if process loopback is unavailable or fails.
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
#[derive(Clone, Copy)]
enum SampleFmt {
    Float32,
    Int16,
    Int24,
    Int32,
}

#[cfg(windows)]
const WAVE_FORMAT_PCM: u16 = 1;
#[cfg(windows)]
const WAVE_FORMAT_IEEE_FLOAT: u16 = 3;
#[cfg(windows)]
const WAVE_FORMAT_EXTENSIBLE: u16 = 0xFFFE;
// KSDATAFORMAT_SUBTYPE_IEEE_FLOAT = {00000003-0000-0010-8000-00aa00389b71}
#[cfg(windows)]
const GUID_IEEE_FLOAT: [u8; 16] = [
    0x03, 0x00, 0x00, 0x00, 0x00, 0x00, 0x10, 0x00, 0x80, 0x00, 0x00, 0xaa, 0x00, 0x38, 0x9b, 0x71,
];
// KSDATAFORMAT_SUBTYPE_PCM = {00000001-0000-0010-8000-00aa00389b71}
#[cfg(windows)]
const GUID_PCM: [u8; 16] = [
    0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x10, 0x00, 0x80, 0x00, 0x00, 0xaa, 0x00, 0x38, 0x9b, 0x71,
];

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
) -> Result<(windows::Win32::Media::Audio::IAudioClient, u32, u16, SampleFmt), String> {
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

    Ok((audio_client, sample_rate, channels, SampleFmt::Float32))
}

#[cfg(windows)]
unsafe fn open_system_loopback_client(
) -> Result<(windows::Win32::Media::Audio::IAudioClient, u32, u16, SampleFmt), String> {
    use windows::Win32::Media::Audio::{
        eConsole, eRender, IAudioClient, IMMDeviceEnumerator, MMDeviceEnumerator,
        AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_LOOPBACK, WAVEFORMATEX,
    };
    use windows::Win32::System::Com::{CoCreateInstance, CoTaskMemFree, CLSCTX_ALL};

    let enumerator: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)
        .map_err(|e| format!("MMDeviceEnumerator failed: {e}"))?;
    let device = enumerator
        .GetDefaultAudioEndpoint(eRender, eConsole)
        .map_err(|e| format!("GetDefaultAudioEndpoint failed: {e}"))?;
    let audio_client: IAudioClient = device
        .Activate(CLSCTX_ALL, None)
        .map_err(|e| format!("IMMDevice::Activate failed: {e}"))?;

    let mix_ptr: *mut WAVEFORMATEX = audio_client
        .GetMixFormat()
        .map_err(|e| format!("GetMixFormat failed: {e}"))?;
    if mix_ptr.is_null() {
        return Err("GetMixFormat returned null".to_string());
    }

    let sample_rate = (*mix_ptr).nSamplesPerSec;
    let channels = (*mix_ptr).nChannels;
    let bits = (*mix_ptr).wBitsPerSample;
    let format_tag = (*mix_ptr).wFormatTag;
    let cb_size = (*mix_ptr).cbSize;

    // Inspect WAVEFORMATEXTENSIBLE::SubFormat (at byte offset 24, 16 bytes) when extensible
    let sample_fmt = if format_tag == WAVE_FORMAT_IEEE_FLOAT && bits == 32 {
        Some(SampleFmt::Float32)
    } else if format_tag == WAVE_FORMAT_PCM {
        match bits {
            16 => Some(SampleFmt::Int16),
            24 => Some(SampleFmt::Int24),
            32 => Some(SampleFmt::Int32),
            _ => None,
        }
    } else if format_tag == WAVE_FORMAT_EXTENSIBLE && cb_size >= 22 {
        let ext_bytes = std::slice::from_raw_parts(mix_ptr as *const u8, 40);
        let sub_guid = &ext_bytes[24..40];
        if sub_guid == GUID_IEEE_FLOAT && bits == 32 {
            Some(SampleFmt::Float32)
        } else if sub_guid == GUID_PCM {
            match bits {
                16 => Some(SampleFmt::Int16),
                24 => Some(SampleFmt::Int24),
                32 => Some(SampleFmt::Int32),
                _ => None,
            }
        } else {
            None
        }
    } else {
        None
    };

    let init_res = if sample_fmt.is_some() {
        audio_client.Initialize(
            AUDCLNT_SHAREMODE_SHARED,
            AUDCLNT_STREAMFLAGS_LOOPBACK,
            1_000_000, // 100ms buffer
            0,
            mix_ptr,
            None,
        )
    } else {
        Err(windows_core::Error::empty())
    };
    CoTaskMemFree(Some(mix_ptr as *const std::ffi::c_void));

    let fmt = sample_fmt.ok_or_else(|| "unsupported audio mix format".to_string())?;
    init_res.map_err(|e| format!("system loopback Initialize failed: {e}"))?;
    if sample_rate == 0 || channels == 0 {
        return Err("invalid system loopback audio parameters".to_string());
    }
    Ok((audio_client, sample_rate, channels, fmt))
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

        let opened = match target_pid {
            Some(pid) => match open_process_loopback_client(pid) {
                Ok(client) => {
                    log_info(&format!(
                        "[wasapi] process loopback active for browser pid={pid} ({}Hz {}ch f32)",
                        client.1, client.2
                    ));
                    Ok(client)
                }
                Err(err) => {
                    log_info(&format!(
                        "[wasapi] process loopback unavailable for pid={pid} ({err}); falling back to system loopback"
                    ));
                    open_system_loopback_client()
                }
            },
            None => {
                log_info("[wasapi] target browser pid unavailable; using system loopback");
                open_system_loopback_client()
            }
        };

        let (audio_client, sample_rate, channels, fmt) = match opened {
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

        if audio_client.Start().is_err() {
            init_failed.store(true, Ordering::SeqCst);
            return None;
        }

        let ch_usize = usize::from(channels);
        while !stop_flag.load(Ordering::Relaxed) {
            let mut packet_frames = capture_client.GetNextPacketSize().unwrap_or(0);
            if packet_frames == 0 {
                thread::sleep(Duration::from_millis(5));
                continue;
            }

            while packet_frames > 0 {
                let mut data_ptr: *mut u8 = std::ptr::null_mut();
                let mut frames_read: u32 = 0;
                let mut flags: u32 = 0;
                if capture_client
                    .GetBuffer(&mut data_ptr, &mut frames_read, &mut flags, None, None)
                    .is_err()
                {
                    break;
                }

                if recording_started.load(Ordering::Relaxed) {
                    let sample_count = (frames_read as usize) * ch_usize;
                    if (flags & (AUDCLNT_BUFFERFLAGS_SILENT.0 as u32)) != 0 || data_ptr.is_null() {
                        let zeros = vec![0u8; sample_count * 4];
                        if writer.write_all(&zeros).is_ok() {
                            total_bytes += zeros.len() as u64;
                        }
                    } else {
                        match fmt {
                            SampleFmt::Float32 => {
                                let bytes = std::slice::from_raw_parts(data_ptr, sample_count * 4);
                                if writer.write_all(bytes).is_ok() {
                                    total_bytes += bytes.len() as u64;
                                }
                            }
                            SampleFmt::Int16 => {
                                let pcm16 = std::slice::from_raw_parts(
                                    data_ptr as *const i16,
                                    sample_count,
                                );
                                let mut out = Vec::with_capacity(sample_count * 4);
                                for &s in pcm16 {
                                    let f = f32::from(s) / 32768.0;
                                    out.extend_from_slice(&f.to_le_bytes());
                                }
                                if writer.write_all(&out).is_ok() {
                                    total_bytes += out.len() as u64;
                                }
                            }
                            SampleFmt::Int24 => {
                                let raw = std::slice::from_raw_parts(data_ptr, sample_count * 3);
                                let mut out = Vec::with_capacity(sample_count * 4);
                                for chunk in raw.chunks_exact(3) {
                                    let sign = if (chunk[2] & 0x80) != 0 { 0xFF } else { 0x00 };
                                    let v = i32::from_le_bytes([chunk[0], chunk[1], chunk[2], sign]);
                                    let f = (v as f32) / 8_388_608.0;
                                    out.extend_from_slice(&f.to_le_bytes());
                                }
                                if writer.write_all(&out).is_ok() {
                                    total_bytes += out.len() as u64;
                                }
                            }
                            SampleFmt::Int32 => {
                                let pcm32 = std::slice::from_raw_parts(
                                    data_ptr as *const i32,
                                    sample_count,
                                );
                                let mut out = Vec::with_capacity(sample_count * 4);
                                for &s in pcm32 {
                                    let f = (s as f32) / 2_147_483_648.0;
                                    out.extend_from_slice(&f.to_le_bytes());
                                }
                                if writer.write_all(&out).is_ok() {
                                    total_bytes += out.len() as u64;
                                }
                            }
                        }
                    }
                }

                let _ = capture_client.ReleaseBuffer(frames_read);
                packet_frames = capture_client.GetNextPacketSize().unwrap_or(0);
            }
        }

        let _ = audio_client.Stop();
        let _ = writer.flush();

        Some(WasapiRecordingResult {
            pcm_path,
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
    fmt: SampleFmt,
) -> Vec<u8> {
    use windows::Win32::Media::Audio::AUDCLNT_BUFFERFLAGS_SILENT;
    let sample_count = (frames_read as usize) * usize::from(channels);
    if (flags & (AUDCLNT_BUFFERFLAGS_SILENT.0 as u32)) != 0 || data_ptr.is_null() {
        return vec![0u8; sample_count * 4];
    }
    match fmt {
        SampleFmt::Float32 => std::slice::from_raw_parts(data_ptr, sample_count * 4).to_vec(),
        SampleFmt::Int16 => {
            let pcm16 = std::slice::from_raw_parts(data_ptr as *const i16, sample_count);
            let mut out = Vec::with_capacity(sample_count * 4);
            for &s in pcm16 {
                let f = f32::from(s) / 32768.0;
                out.extend_from_slice(&f.to_le_bytes());
            }
            out
        }
        SampleFmt::Int24 => {
            let raw = std::slice::from_raw_parts(data_ptr, sample_count * 3);
            let mut out = Vec::with_capacity(sample_count * 4);
            for chunk in raw.chunks_exact(3) {
                let sign = if (chunk[2] & 0x80) != 0 { 0xFF } else { 0x00 };
                let v = i32::from_le_bytes([chunk[0], chunk[1], chunk[2], sign]);
                let f = (v as f32) / 8_388_608.0;
                out.extend_from_slice(&f.to_le_bytes());
            }
            out
        }
        SampleFmt::Int32 => {
            let pcm32 = std::slice::from_raw_parts(data_ptr as *const i32, sample_count);
            let mut out = Vec::with_capacity(sample_count * 4);
            for &s in pcm32 {
                let f = (s as f32) / 2_147_483_648.0;
                out.extend_from_slice(&f.to_le_bytes());
            }
            out
        }
    }
}

#[cfg(windows)]
fn capture_loopback_ring_thread(
    target_pid: Option<u32>,
    ring: AudioRingBuffer,
    stop_flag: Arc<AtomicBool>,
) {
    use windows::Win32::Media::Audio::IAudioCaptureClient;
    use windows::Win32::System::Com::{CoInitializeEx, COINIT_MULTITHREADED};

    unsafe {
        let co_ok = CoInitializeEx(None, COINIT_MULTITHREADED).is_ok();
        let _com_guard = ComGuard(co_ok);

        let opened = match target_pid {
            Some(pid) => match open_process_loopback_client(pid) {
                Ok(v) => {
                    log_info(&format!(
                        "[wasapi-replay] process loopback active for browser pid={pid} ({}Hz {}ch)",
                        v.1, v.2
                    ));
                    Ok(v)
                }
                Err(err) => {
                    log_info(&format!(
                        "[wasapi-replay] process loopback unavailable for pid={pid} ({err}); falling back to system loopback"
                    ));
                    open_system_loopback_client()
                }
            },
            None => open_system_loopback_client(),
        };

        let Ok((audio_client, sample_rate, channels, fmt)) = opened else {
            return;
        };
        let Ok(capture_client) = audio_client.GetService::<IAudioCaptureClient>() else {
            return;
        };
        ring.set_format(sample_rate, channels);
        if audio_client.Start().is_err() {
            return;
        }

        while !stop_flag.load(Ordering::Relaxed) {
            let mut packet_frames = capture_client.GetNextPacketSize().unwrap_or(0);
            if packet_frames == 0 {
                thread::sleep(Duration::from_millis(8));
                continue;
            }
            while packet_frames > 0 {
                let mut data_ptr: *mut u8 = std::ptr::null_mut();
                let mut frames_read: u32 = 0;
                let mut flags: u32 = 0;
                if capture_client
                    .GetBuffer(&mut data_ptr, &mut frames_read, &mut flags, None, None)
                    .is_err()
                {
                    break;
                }
                if frames_read > 0 {
                    let now_ms = SystemTime::now()
                        .duration_since(UNIX_EPOCH)
                        .map(|d| d.as_secs_f64() * 1000.0)
                        .unwrap_or(0.0);
                    let pcm = convert_packet_to_f32le(data_ptr, frames_read, channels, flags, fmt);
                    ring.push_chunk(now_ms, frames_read, pcm);
                }
                let _ = capture_client.ReleaseBuffer(frames_read);
                packet_frames = capture_client.GetNextPacketSize().unwrap_or(0);
            }
        }

        let _ = audio_client.Stop();
    }
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;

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
            let (client, rate, ch, _) = res.unwrap();
            assert_eq!(rate, 48_000);
            assert_eq!(ch, 2);
            let _ = client.Start();
            thread::sleep(Duration::from_millis(30));
            let _ = client.Stop();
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
}
