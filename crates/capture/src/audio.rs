use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use windows::core::GUID;
use windows::Win32::Media::Audio::{
    eCapture, eConsole, eRender, EDataFlow, IAudioCaptureClient, IAudioClient, IMMDeviceEnumerator,
    MMDeviceEnumerator, AUDCLNT_BUFFERFLAGS_SILENT, AUDCLNT_SHAREMODE_SHARED,
    AUDCLNT_STREAMFLAGS_LOOPBACK, WAVEFORMATEX, WAVEFORMATEXTENSIBLE,
};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize, CLSCTX_ALL,
    COINIT_MULTITHREADED,
};

pub const AUDIO_SAMPLE_RATE: u32 = 48_000;
pub const AUDIO_CHANNELS: u16 = 2;

const MAX_RING_FRAMES: usize = (AUDIO_SAMPLE_RATE as usize * 2) / 5; // ~400ms cap
const WAVE_FORMAT_PCM_TAG: u16 = 1;
const WAVE_FORMAT_IEEE_FLOAT_TAG: u16 = 3;
const WAVE_FORMAT_EXTENSIBLE_TAG: u16 = 0xFFFE;
const SUBTYPE_PCM_GUID: GUID = GUID::from_u128(0x00000001_0000_0010_8000_00aa00389b71);
const SUBTYPE_IEEE_FLOAT_GUID: GUID = GUID::from_u128(0x00000003_0000_0010_8000_00aa00389b71);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct AudioCaptureConfig {
    pub system_audio: bool,
    pub microphone: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SampleFormat {
    Pcm16,
    Pcm32,
    Float32,
}

#[derive(Debug, Clone, Copy)]
struct EndpointFormat {
    sample_rate: u32,
    channels: u16,
    block_align: usize,
    sample_fmt: SampleFormat,
}

struct ActiveEndpoint {
    client: IAudioClient,
    capture: IAudioCaptureClient,
    format: EndpointFormat,
}

struct AudioRings {
    sys: VecDeque<(f32, f32)>,
    mic: VecDeque<(f32, f32)>,
}

impl AudioRings {
    fn new() -> Self {
        Self {
            sys: VecDeque::with_capacity(4096),
            mic: VecDeque::with_capacity(4096),
        }
    }

    fn clear(&mut self) {
        self.sys.clear();
        self.mic.clear();
    }
}

struct ComInitGuard {
    initialized: bool,
}

impl Drop for ComInitGuard {
    fn drop(&mut self) {
        if self.initialized {
            unsafe {
                CoUninitialize();
            }
        }
    }
}

/// Captures system loopback audio and/or default microphone via WASAPI,
/// resampling each stream to 48 kHz stereo and mixing on demand.
pub struct AudioMixerCapture {
    rings: Arc<Mutex<AudioRings>>,
    stop_flag: Arc<AtomicBool>,
    sys_enabled: Arc<AtomicBool>,
    mic_enabled: Arc<AtomicBool>,
    status: Arc<Mutex<String>>,
    worker: Option<JoinHandle<()>>,
}

impl AudioMixerCapture {
    pub fn start(
        cfg: AudioCaptureConfig,
        paused_flag: Arc<AtomicBool>,
        sys_enabled: Arc<AtomicBool>,
        mic_enabled: Arc<AtomicBool>,
    ) -> Self {
        let rings = Arc::new(Mutex::new(AudioRings::new()));
        let stop_flag = Arc::new(AtomicBool::new(false));
        let status = Arc::new(Mutex::new("正在初始化音频...".to_string()));
        let (ready_tx, ready_rx) = mpsc::channel::<()>();

        let worker_rings = rings.clone();
        let worker_stop = stop_flag.clone();
        let worker_sys = sys_enabled.clone();
        let worker_mic = mic_enabled.clone();
        let worker_status = status.clone();

        let worker = thread::spawn(move || {
            let hr = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
            let _com_guard = ComInitGuard {
                initialized: hr.is_ok(),
            };

            let enumerator: Option<IMMDeviceEnumerator> =
                unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL).ok() };

            let sys_ep = if cfg.system_audio {
                enumerator.as_ref().and_then(|e| unsafe {
                    open_capture_endpoint(e, eRender, AUDCLNT_STREAMFLAGS_LOOPBACK).ok()
                })
            } else {
                None
            };

            let mic_ep = if cfg.microphone {
                enumerator
                    .as_ref()
                    .and_then(|e| unsafe { open_capture_endpoint(e, eCapture, 0).ok() })
            } else {
                None
            };

            let status_text = format_audio_status(cfg, sys_ep.is_some(), mic_ep.is_some());
            if let Ok(mut st) = worker_status.lock() {
                *st = status_text;
            }
            let _ = ready_tx.send(());

            if sys_ep.is_none() && mic_ep.is_none() {
                while !worker_stop.load(Ordering::Acquire) {
                    thread::sleep(Duration::from_millis(25));
                }
                return;
            }

            let mut scratch_sys: Vec<(f32, f32)> = Vec::with_capacity(2048);
            let mut scratch_mic: Vec<(f32, f32)> = Vec::with_capacity(2048);

            while !worker_stop.load(Ordering::Acquire) {
                let paused = paused_flag.load(Ordering::Acquire);
                scratch_sys.clear();
                scratch_mic.clear();

                if let Some(ep) = &sys_ep {
                    let _ = unsafe { drain_endpoint_packets(ep, &mut scratch_sys) };
                }
                if let Some(ep) = &mic_ep {
                    let _ = unsafe { drain_endpoint_packets(ep, &mut scratch_mic) };
                }

                if let Ok(mut guard) = worker_rings.lock() {
                    if paused {
                        guard.clear();
                    } else {
                        if worker_sys.load(Ordering::Acquire) && !scratch_sys.is_empty() {
                            push_ring_capped(&mut guard.sys, &scratch_sys);
                        } else if !worker_sys.load(Ordering::Acquire) {
                            guard.sys.clear();
                        }
                        if worker_mic.load(Ordering::Acquire) && !scratch_mic.is_empty() {
                            push_ring_capped(&mut guard.mic, &scratch_mic);
                        } else if !worker_mic.load(Ordering::Acquire) {
                            guard.mic.clear();
                        }
                    }
                }

                thread::sleep(Duration::from_millis(10));
            }

            if let Some(ep) = &sys_ep {
                unsafe {
                    let _ = ep.client.Stop();
                }
            }
            if let Some(ep) = &mic_ep {
                unsafe {
                    let _ = ep.client.Stop();
                }
            }
        });

        let _ = ready_rx.recv_timeout(Duration::from_millis(500));

        Self {
            rings,
            stop_flag,
            sys_enabled,
            mic_enabled,
            status,
            worker: Some(worker),
        }
    }

    pub fn status_message(&self) -> String {
        self.status
            .lock()
            .map(|g| g.clone())
            .unwrap_or_else(|_| "音频已就绪".to_string())
    }

    /// Drains exactly `stereo_frames` of mixed 48 kHz stereo `i16` little-endian PCM bytes,
    /// zero-padding any silent tail when WASAPI produces no packets.
    pub fn take_mixed_pcm_i16(&self, stereo_frames: usize) -> Vec<u8> {
        let sys_on = self.sys_enabled.load(Ordering::Acquire);
        let mic_on = self.mic_enabled.load(Ordering::Acquire);
        if let Ok(mut guard) = self.rings.lock() {
            let AudioRings { sys, mic } = &mut *guard;
            mix_rings_to_pcm_i16(sys, mic, stereo_frames, sys_on, mic_on)
        } else {
            vec![0u8; stereo_frames * 4]
        }
    }
}

impl Drop for AudioMixerCapture {
    fn drop(&mut self) {
        self.stop_flag.store(true, Ordering::Release);
        if let Some(handle) = self.worker.take() {
            let _ = handle.join();
        }
    }
}

fn format_audio_status(cfg: AudioCaptureConfig, has_sys: bool, has_mic: bool) -> String {
    match (cfg.system_audio, cfg.microphone, has_sys, has_mic) {
        (true, true, true, true) => "系统音 + 麦克风".to_string(),
        (true, true, true, false) => "系统音（未检测到麦克风）".to_string(),
        (true, true, false, true) => "麦克风（系统音不可用）".to_string(),
        (true, false, true, _) => "系统音".to_string(),
        (false, true, _, true) => "麦克风".to_string(),
        (false, false, _, _) => "仅录制画面".to_string(),
        _ => "音频设备不可用，仅录制画面".to_string(),
    }
}

fn push_ring_capped(ring: &mut VecDeque<(f32, f32)>, samples: &[(f32, f32)]) {
    ring.extend(samples.iter().copied());
    if ring.len() > MAX_RING_FRAMES {
        let excess = ring.len() - MAX_RING_FRAMES;
        ring.drain(..excess);
    }
}

fn mix_rings_to_pcm_i16(
    sys_ring: &mut VecDeque<(f32, f32)>,
    mic_ring: &mut VecDeque<(f32, f32)>,
    stereo_frames: usize,
    sys_on: bool,
    mic_on: bool,
) -> Vec<u8> {
    let mut out = Vec::with_capacity(stereo_frames * 4);
    for _ in 0..stereo_frames {
        let (sl, sr) = if sys_on {
            sys_ring.pop_front().unwrap_or((0.0, 0.0))
        } else {
            let _ = sys_ring.pop_front();
            (0.0, 0.0)
        };
        let (ml, mr) = if mic_on {
            mic_ring.pop_front().unwrap_or((0.0, 0.0))
        } else {
            let _ = mic_ring.pop_front();
            (0.0, 0.0)
        };
        let l = (sl + ml).clamp(-1.0, 1.0);
        let r = (sr + mr).clamp(-1.0, 1.0);
        let il = (l * 32767.0).round().clamp(-32768.0, 32767.0) as i16;
        let ir = (r * 32767.0).round().clamp(-32768.0, 32767.0) as i16;
        out.extend_from_slice(&il.to_le_bytes());
        out.extend_from_slice(&ir.to_le_bytes());
    }
    out
}

unsafe fn open_capture_endpoint(
    enumerator: &IMMDeviceEnumerator,
    flow: EDataFlow,
    stream_flags: u32,
) -> windows::core::Result<ActiveEndpoint> {
    let device = enumerator.GetDefaultAudioEndpoint(flow, eConsole)?;
    let client: IAudioClient = device.Activate(CLSCTX_ALL, None)?;
    let mix_ptr = client.GetMixFormat()?;
    if mix_ptr.is_null() {
        return Err(windows::core::Error::from_hresult(
            windows::Win32::Foundation::E_POINTER,
        ));
    }

    let parsed = parse_wave_format(mix_ptr);
    let init_res = client.Initialize(
        AUDCLNT_SHAREMODE_SHARED,
        stream_flags,
        1_000_000, // 100ms shared buffer
        0,
        mix_ptr,
        None,
    );
    CoTaskMemFree(Some(mix_ptr as *const _));
    init_res?;

    let format = parsed
        .ok_or_else(|| windows::core::Error::from_hresult(windows::Win32::Foundation::E_NOTIMPL))?;
    let capture: IAudioCaptureClient = client.GetService()?;
    client.Start()?;
    Ok(ActiveEndpoint {
        client,
        capture,
        format,
    })
}

unsafe fn parse_wave_format(ptr: *const WAVEFORMATEX) -> Option<EndpointFormat> {
    let wf = std::ptr::read_unaligned(ptr);
    let sample_rate = wf.nSamplesPerSec;
    let channels = wf.nChannels;
    let block_align = wf.nBlockAlign as usize;
    let bits = wf.wBitsPerSample;

    let sample_fmt = match wf.wFormatTag {
        WAVE_FORMAT_IEEE_FLOAT_TAG if bits == 32 => SampleFormat::Float32,
        WAVE_FORMAT_PCM_TAG if bits == 16 => SampleFormat::Pcm16,
        WAVE_FORMAT_PCM_TAG if bits == 32 => SampleFormat::Pcm32,
        WAVE_FORMAT_EXTENSIBLE_TAG => {
            let ext = std::ptr::read_unaligned(ptr as *const WAVEFORMATEXTENSIBLE);
            let sub_fmt = ext.SubFormat;
            if sub_fmt == SUBTYPE_IEEE_FLOAT_GUID && bits == 32 {
                SampleFormat::Float32
            } else if sub_fmt == SUBTYPE_PCM_GUID && bits == 16 {
                SampleFormat::Pcm16
            } else if sub_fmt == SUBTYPE_PCM_GUID && bits == 32 {
                SampleFormat::Pcm32
            } else {
                return None;
            }
        }
        _ => return None,
    };

    if sample_rate == 0 || channels == 0 || block_align == 0 {
        return None;
    }

    Some(EndpointFormat {
        sample_rate,
        channels,
        block_align,
        sample_fmt,
    })
}

unsafe fn drain_endpoint_packets(
    ep: &ActiveEndpoint,
    out: &mut Vec<(f32, f32)>,
) -> windows::core::Result<()> {
    let mut raw_stereo = Vec::new();
    loop {
        let next_frames = ep.capture.GetNextPacketSize()?;
        if next_frames == 0 {
            break;
        }
        let mut data_ptr: *mut u8 = std::ptr::null_mut();
        let mut frames_read = 0_u32;
        let mut flags = 0_u32;
        ep.capture
            .GetBuffer(&mut data_ptr, &mut frames_read, &mut flags, None, None)?;

        let frame_count = frames_read as usize;
        if frame_count > 0 {
            if (flags & (AUDCLNT_BUFFERFLAGS_SILENT.0 as u32)) != 0 || data_ptr.is_null() {
                raw_stereo.resize(frame_count, (0.0, 0.0));
            } else {
                let byte_len = frame_count * ep.format.block_align;
                let bytes = std::slice::from_raw_parts(data_ptr, byte_len);
                decode_frames_to_stereo(bytes, frame_count, ep.format, &mut raw_stereo);
            }
            if ep.format.sample_rate == AUDIO_SAMPLE_RATE {
                out.extend_from_slice(&raw_stereo);
            } else {
                resample_stereo(&raw_stereo, ep.format.sample_rate, AUDIO_SAMPLE_RATE, out);
            }
        }

        ep.capture.ReleaseBuffer(frames_read)?;
    }
    Ok(())
}

fn decode_frames_to_stereo(
    bytes: &[u8],
    frame_count: usize,
    fmt: EndpointFormat,
    out: &mut Vec<(f32, f32)>,
) {
    out.clear();
    out.reserve(frame_count);
    let ch_count = fmt.channels as usize;
    for frame in 0..frame_count {
        let base = frame * fmt.block_align;
        let l = read_sample_f32(&bytes[base..], 0, fmt.sample_fmt);
        let r = if ch_count >= 2 {
            read_sample_f32(&bytes[base..], 1, fmt.sample_fmt)
        } else {
            l
        };
        out.push((l, r));
    }
}

#[inline]
fn read_sample_f32(frame_bytes: &[u8], ch: usize, fmt: SampleFormat) -> f32 {
    match fmt {
        SampleFormat::Float32 => {
            let off = ch * 4;
            if off + 4 <= frame_bytes.len() {
                let arr = [
                    frame_bytes[off],
                    frame_bytes[off + 1],
                    frame_bytes[off + 2],
                    frame_bytes[off + 3],
                ];
                let v = f32::from_le_bytes(arr);
                if v.is_finite() {
                    v.clamp(-1.0, 1.0)
                } else {
                    0.0
                }
            } else {
                0.0
            }
        }
        SampleFormat::Pcm16 => {
            let off = ch * 2;
            if off + 2 <= frame_bytes.len() {
                let v = i16::from_le_bytes([frame_bytes[off], frame_bytes[off + 1]]);
                (v as f32 / 32768.0).clamp(-1.0, 1.0)
            } else {
                0.0
            }
        }
        SampleFormat::Pcm32 => {
            let off = ch * 4;
            if off + 4 <= frame_bytes.len() {
                let v = i32::from_le_bytes([
                    frame_bytes[off],
                    frame_bytes[off + 1],
                    frame_bytes[off + 2],
                    frame_bytes[off + 3],
                ]);
                (v as f32 / 2_147_483_648.0).clamp(-1.0, 1.0)
            } else {
                0.0
            }
        }
    }
}

/// Linearly resamples stereo `f32` audio from `src_rate` to `dst_rate` and appends to `out`.
pub fn resample_stereo(
    input: &[(f32, f32)],
    src_rate: u32,
    dst_rate: u32,
    out: &mut Vec<(f32, f32)>,
) {
    if input.is_empty() || src_rate == 0 || dst_rate == 0 {
        return;
    }
    if src_rate == dst_rate {
        out.extend_from_slice(input);
        return;
    }
    let out_len = ((input.len() as u64 * dst_rate as u64) as f64 / src_rate as f64)
        .round()
        .max(1.0) as usize;
    out.reserve(out_len);
    let step = src_rate as f64 / dst_rate as f64;
    let max_idx = input.len() - 1;
    for i in 0..out_len {
        let pos = i as f64 * step;
        let idx0 = (pos.floor() as usize).min(max_idx);
        let idx1 = (idx0 + 1).min(max_idx);
        let frac = (pos - idx0 as f64) as f32;
        let (l0, r0) = input[idx0];
        let (l1, r1) = input[idx1];
        out.push((l0 + (l1 - l0) * frac, r0 + (r1 - r0) * frac));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resample_stereo_and_mix_clamps_cleanly() {
        // 44.1 kHz -> 48 kHz over 441 frames should produce 480 frames.
        let src: Vec<(f32, f32)> = (0..441)
            .map(|i| {
                let t = i as f32 / 441.0;
                (0.75 * (t * std::f32::consts::TAU).sin(), 0.75)
            })
            .collect();
        let mut resampled = Vec::new();
        resample_stereo(&src, 44_100, AUDIO_SAMPLE_RATE, &mut resampled);
        assert_eq!(resampled.len(), 480);

        let mut sys = VecDeque::from(vec![(0.85, -0.9), (0.25, 0.25)]);
        let mut mic = VecDeque::from(vec![(0.80, -0.7), (-0.1, 0.5)]);
        let pcm = mix_rings_to_pcm_i16(&mut sys, &mut mic, 2, true, true);
        assert_eq!(pcm.len(), 8);

        let l0 = i16::from_le_bytes([pcm[0], pcm[1]]);
        let r0 = i16::from_le_bytes([pcm[2], pcm[3]]);
        let l1 = i16::from_le_bytes([pcm[4], pcm[5]]);
        let r1 = i16::from_le_bytes([pcm[6], pcm[7]]);
        assert_eq!(l0, 32767);
        assert_eq!(r0, -32767);
        assert!(l1 > 4000 && l1 < 5500);
        assert!(r1 > 24000 && r1 < 25000);
    }

    #[test]
    fn take_mixed_pcm_zero_fills_silence_and_respects_mute_flags() {
        let mut sys = VecDeque::from(vec![(0.5, 0.5), (0.5, 0.5)]);
        let mut mic = VecDeque::from(vec![(0.25, -0.25), (0.25, -0.25)]);

        // Sys muted, mic enabled, request 4 frames -> first 2 have mic, last 2 are silence.
        let pcm = mix_rings_to_pcm_i16(&mut sys, &mut mic, 4, false, true);
        assert_eq!(pcm.len(), 16);
        assert!(sys.is_empty());
        assert!(mic.is_empty());

        let l0 = i16::from_le_bytes([pcm[0], pcm[1]]);
        let r0 = i16::from_le_bytes([pcm[2], pcm[3]]);
        assert!((l0 - 8192).abs() <= 2);
        assert!((r0 + 8192).abs() <= 2);

        // Tail padding must be exact zero bytes.
        assert_eq!(&pcm[8..16], &[0u8; 8]);
    }
}
