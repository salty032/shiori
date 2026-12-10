use std::fs::File;
use std::io::{BufWriter, Write};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::Duration;

#[derive(Debug, Clone)]
pub struct WasapiRecordingResult {
    pub pcm_path: PathBuf,
    pub sample_rate: u32,
    pub channels: u16,
    pub total_bytes: u64,
}

pub struct WasapiHandle {
    join: JoinHandle<Option<WasapiRecordingResult>>,
}

impl WasapiHandle {
    pub fn finish(self) -> Option<WasapiRecordingResult> {
        self.join.join().ok().flatten()
    }
}

/// Starts capturing Windows system loopback audio (WASAPI `AUDCLNT_STREAMFLAGS_LOOPBACK`)
/// as 32-bit float interleaved PCM into `pcm_path` until `stop_flag` is set.
#[cfg(windows)]
pub fn start_wasapi_loopback(
    pcm_path: PathBuf,
    recording_started: Arc<AtomicBool>,
    stop_flag: Arc<AtomicBool>,
    init_failed: Arc<AtomicBool>,
) -> WasapiHandle {
    let join = thread::spawn(move || {
        capture_loopback_thread(pcm_path, recording_started, stop_flag, init_failed)
    });
    WasapiHandle { join }
}

#[cfg(not(windows))]
pub fn start_wasapi_loopback(
    _pcm_path: PathBuf,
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
fn capture_loopback_thread(
    pcm_path: PathBuf,
    recording_started: Arc<AtomicBool>,
    stop_flag: Arc<AtomicBool>,
    init_failed: Arc<AtomicBool>,
) -> Option<WasapiRecordingResult> {
    use windows::Win32::Media::Audio::{
        eConsole, eRender, IAudioCaptureClient, IAudioClient, IMMDeviceEnumerator,
        MMDeviceEnumerator, AUDCLNT_BUFFERFLAGS_SILENT, AUDCLNT_SHAREMODE_SHARED,
        AUDCLNT_STREAMFLAGS_LOOPBACK, WAVEFORMATEX,
    };
    use windows::Win32::System::Com::{
        CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize, CLSCTX_ALL,
        COINIT_MULTITHREADED,
    };

    const WAVE_FORMAT_PCM: u16 = 1;
    const WAVE_FORMAT_IEEE_FLOAT: u16 = 3;
    const WAVE_FORMAT_EXTENSIBLE: u16 = 0xFFFE;
    // KSDATAFORMAT_SUBTYPE_IEEE_FLOAT = {00000003-0000-0010-8000-00aa00389b71}
    const GUID_IEEE_FLOAT: [u8; 16] = [
        0x03, 0x00, 0x00, 0x00, 0x00, 0x00, 0x10, 0x00, 0x80, 0x00, 0x00, 0xaa, 0x00, 0x38, 0x9b,
        0x71,
    ];
    // KSDATAFORMAT_SUBTYPE_PCM = {00000001-0000-0010-8000-00aa00389b71}
    const GUID_PCM: [u8; 16] = [
        0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x10, 0x00, 0x80, 0x00, 0x00, 0xaa, 0x00, 0x38, 0x9b,
        0x71,
    ];

    #[derive(Clone, Copy)]
    enum SampleFmt {
        Float32,
        Int16,
        Int24,
        Int32,
    }

    struct ComGuard(bool);
    impl Drop for ComGuard {
        fn drop(&mut self) {
            if self.0 {
                unsafe {
                    CoUninitialize();
                }
            }
        }
    }

    unsafe {
        let hr = CoInitializeEx(None, COINIT_MULTITHREADED);
        let _com = ComGuard(hr.is_ok());

        let enumerator: IMMDeviceEnumerator =
            match CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL) {
                Ok(e) => e,
                Err(_) => {
                    init_failed.store(true, Ordering::SeqCst);
                    return None;
                }
            };
        let device = match enumerator.GetDefaultAudioEndpoint(eRender, eConsole) {
            Ok(d) => d,
            Err(_) => {
                init_failed.store(true, Ordering::SeqCst);
                return None;
            }
        };
        let audio_client: IAudioClient = match device.Activate(CLSCTX_ALL, None) {
            Ok(c) => c,
            Err(_) => {
                init_failed.store(true, Ordering::SeqCst);
                return None;
            }
        };

        let mix_ptr: *mut WAVEFORMATEX = match audio_client.GetMixFormat() {
            Ok(p) if !p.is_null() => p,
            _ => {
                init_failed.store(true, Ordering::SeqCst);
                return None;
            }
        };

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
        let Some(fmt) = sample_fmt else {
            init_failed.store(true, Ordering::SeqCst);
            return None;
        };
        if init_res.is_err() || sample_rate == 0 || channels == 0 {
            init_failed.store(true, Ordering::SeqCst);
            return None;
        }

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
