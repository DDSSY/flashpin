use std::borrow::Cow;
use std::path::PathBuf;
use std::time::Duration;

use image::imageops::FilterType;
use image::{ImageBuffer, Rgba};
use windows::core::PCWSTR;
use windows::Win32::Media::MediaFoundation::{
    IMFAttributes, IMFMediaBuffer, IMFMediaType, IMFSample, IMFSinkWriter, MFAudioFormat_AAC,
    MFAudioFormat_PCM, MFCreateAttributes, MFCreateMediaType, MFCreateMemoryBuffer, MFCreateSample,
    MFCreateSinkWriterFromURL, MFMediaType_Audio, MFMediaType_Video, MFShutdown, MFStartup,
    MFVideoFormat_H264, MFVideoFormat_RGB32, MFVideoInterlace_Progressive, MFSTARTUP_NOSOCKET,
    MF_MT_AAC_PAYLOAD_TYPE, MF_MT_AUDIO_AVG_BYTES_PER_SECOND, MF_MT_AUDIO_BITS_PER_SAMPLE,
    MF_MT_AUDIO_BLOCK_ALIGNMENT, MF_MT_AUDIO_NUM_CHANNELS, MF_MT_AUDIO_SAMPLES_PER_SECOND,
    MF_MT_AVG_BITRATE, MF_MT_FRAME_RATE, MF_MT_FRAME_SIZE, MF_MT_INTERLACE_MODE, MF_MT_MAJOR_TYPE,
    MF_MT_MPEG2_PROFILE, MF_MT_PIXEL_ASPECT_RATIO, MF_MT_SUBTYPE,
    MF_READWRITE_ENABLE_HARDWARE_TRANSFORMS, MF_VERSION,
};

use crate::{CaptureError, CapturedImage, Result};

#[inline]
fn pack_u32_pair(high: u32, low: u32) -> u64 {
    ((high as u64) << 32) | (low as u64)
}

/// AAC audio configuration for `Mp4Recorder`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Mp4AudioOptions {
    pub sample_rate: u32,
    pub channels: u16,
    pub bitrate_bps: u32,
}

impl Default for Mp4AudioOptions {
    fn default() -> Self {
        Self {
            sample_rate: 48_000,
            channels: 2,
            bitrate_bps: 128_000,
        }
    }
}

/// Hardware/software H.264 MP4 encoder backed by Windows Media Foundation `IMFSinkWriter`.
pub struct Mp4Recorder {
    sink_writer: IMFSinkWriter,
    stream_index: u32,
    audio_stream_index: Option<u32>,
    audio_sample_rate: u32,
    audio_channels: u16,
    audio_samples_written: u64,
    width: u32,
    height: u32,
    fps: u16,
    frames: usize,
    pending_sample: Option<(IMFSample, i64)>,
    output_path: PathBuf,
    mf_started: bool,
}

impl Mp4Recorder {
    /// Creates an MP4 sink writer targeting `output_path` (auto-downscaling above `max_width` and rounding to even pixels).
    pub fn create(
        output_path: impl Into<PathBuf>,
        src_width: u32,
        src_height: u32,
        fps: u16,
        max_width: u32,
    ) -> Result<Self> {
        Self::create_with_audio(output_path, src_width, src_height, fps, max_width, None)
    }

    /// Creates an MP4 sink writer with an optional 16-bit PCM -> AAC audio stream.
    pub fn create_with_audio(
        output_path: impl Into<PathBuf>,
        src_width: u32,
        src_height: u32,
        fps: u16,
        max_width: u32,
        audio: Option<Mp4AudioOptions>,
    ) -> Result<Self> {
        let output_path = output_path.into();
        if let Some(parent) = output_path.parent() {
            std::fs::create_dir_all(parent)?;
        }

        let (scaled_w, scaled_h) = if max_width > 0 && src_width > max_width {
            let ratio = max_width as f32 / src_width as f32;
            (
                max_width,
                ((src_height as f32 * ratio).round() as u32).max(16),
            )
        } else {
            (src_width, src_height)
        };
        let width = (scaled_w & !1).max(16);
        let height = (scaled_h & !1).max(16);
        let fps = fps.clamp(5, 60);

        unsafe {
            MFStartup(MF_VERSION, MFSTARTUP_NOSOCKET)?;
        }

        let init_res = unsafe {
            match Self::init_writer(&output_path, width, height, fps, audio) {
                Ok(ok) => Ok(ok),
                Err(_) if audio.is_some() => {
                    // Graceful fallback to video-only MP4 if AAC MFT is unavailable on host OS.
                    let _ = std::fs::remove_file(&output_path);
                    Self::init_writer(&output_path, width, height, fps, None)
                }
                Err(e) => Err(e),
            }
        };
        match init_res {
            Ok((sink_writer, stream_index, audio_stream_index)) => {
                let aopts = audio.unwrap_or_default();
                Ok(Self {
                    sink_writer,
                    stream_index,
                    audio_stream_index,
                    audio_sample_rate: aopts.sample_rate,
                    audio_channels: aopts.channels,
                    audio_samples_written: 0,
                    width,
                    height,
                    fps,
                    frames: 0,
                    pending_sample: None,
                    output_path,
                    mf_started: true,
                })
            }
            Err(e) => {
                unsafe {
                    let _ = MFShutdown();
                }
                Err(e)
            }
        }
    }

    unsafe fn init_writer(
        output_path: &std::path::Path,
        width: u32,
        height: u32,
        fps: u16,
        audio: Option<Mp4AudioOptions>,
    ) -> Result<(IMFSinkWriter, u32, Option<u32>)> {
        let mut attrs: Option<IMFAttributes> = None;
        MFCreateAttributes(&mut attrs, 1)?;
        if let Some(ref a) = attrs {
            let _ = a.SetUINT32(&MF_READWRITE_ENABLE_HARDWARE_TRANSFORMS, 1);
        }

        let wide_path: Vec<u16> = output_path
            .to_string_lossy()
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();

        let sink_writer =
            MFCreateSinkWriterFromURL(PCWSTR::from_raw(wide_path.as_ptr()), None, attrs.as_ref())?;

        let out_type: IMFMediaType = MFCreateMediaType()?;
        out_type.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
        out_type.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_H264)?;
        let bitrate = ((width as u64) * (height as u64) * (fps as u64) / 4)
            .clamp(1_200_000, 14_000_000) as u32;
        out_type.SetUINT32(&MF_MT_AVG_BITRATE, bitrate)?;
        out_type.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
        out_type.SetUINT64(&MF_MT_FRAME_SIZE, pack_u32_pair(width, height))?;
        out_type.SetUINT64(&MF_MT_FRAME_RATE, pack_u32_pair(fps as u32, 1))?;
        out_type.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, pack_u32_pair(1, 1))?;
        // eAVEncH264VProfile_Main = 77
        let _ = out_type.SetUINT32(&MF_MT_MPEG2_PROFILE, 77);

        let stream_index = sink_writer.AddStream(&out_type)?;

        let in_type: IMFMediaType = MFCreateMediaType()?;
        in_type.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
        in_type.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_RGB32)?;
        in_type.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
        in_type.SetUINT64(&MF_MT_FRAME_SIZE, pack_u32_pair(width, height))?;
        in_type.SetUINT64(&MF_MT_FRAME_RATE, pack_u32_pair(fps as u32, 1))?;
        in_type.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, pack_u32_pair(1, 1))?;

        sink_writer.SetInputMediaType(stream_index, &in_type, None)?;

        let audio_stream_index = if let Some(aopts) = audio {
            let channels = aopts.channels.max(1) as u32;
            let block_align = channels * 2;
            let pcm_avg_bytes = aopts.sample_rate.saturating_mul(block_align);

            let audio_out: IMFMediaType = MFCreateMediaType()?;
            audio_out.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Audio)?;
            audio_out.SetGUID(&MF_MT_SUBTYPE, &MFAudioFormat_AAC)?;
            audio_out.SetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE, 16)?;
            audio_out.SetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND, aopts.sample_rate)?;
            audio_out.SetUINT32(&MF_MT_AUDIO_NUM_CHANNELS, channels)?;
            audio_out.SetUINT32(
                &MF_MT_AUDIO_AVG_BYTES_PER_SECOND,
                (aopts.bitrate_bps / 8).max(8_000),
            )?;
            audio_out.SetUINT32(&MF_MT_AAC_PAYLOAD_TYPE, 0)?;

            let aidx = sink_writer.AddStream(&audio_out)?;

            let audio_in: IMFMediaType = MFCreateMediaType()?;
            audio_in.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Audio)?;
            audio_in.SetGUID(&MF_MT_SUBTYPE, &MFAudioFormat_PCM)?;
            audio_in.SetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE, 16)?;
            audio_in.SetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND, aopts.sample_rate)?;
            audio_in.SetUINT32(&MF_MT_AUDIO_NUM_CHANNELS, channels)?;
            audio_in.SetUINT32(&MF_MT_AUDIO_BLOCK_ALIGNMENT, block_align)?;
            audio_in.SetUINT32(&MF_MT_AUDIO_AVG_BYTES_PER_SECOND, pcm_avg_bytes)?;

            sink_writer.SetInputMediaType(aidx, &audio_in, None)?;
            Some(aidx)
        } else {
            None
        };

        sink_writer.BeginWriting()?;
        Ok((sink_writer, stream_index, audio_stream_index))
    }

    pub fn has_audio_stream(&self) -> bool {
        self.audio_stream_index.is_some()
    }

    pub fn frame_count(&self) -> usize {
        self.frames
    }

    pub fn output_path(&self) -> &std::path::Path {
        &self.output_path
    }

    /// Encodes one captured BGRA frame at timestamp `elapsed` into the MP4 H.264 stream.
    pub fn push_frame(&mut self, img: &CapturedImage, elapsed: Duration) -> Result<()> {
        let fitted = self.fit_bgra(img)?;
        let row_bytes = (self.width as usize) * 4;
        let total_bytes = row_bytes * (self.height as usize);
        let h_usize = self.height as usize;

        unsafe {
            let buffer: IMFMediaBuffer = MFCreateMemoryBuffer(total_bytes as u32)?;
            let mut data_ptr: *mut u8 = std::ptr::null_mut();
            buffer.Lock(&mut data_ptr, None, None)?;
            if data_ptr.is_null() {
                let _ = buffer.Unlock();
                return Err(CaptureError::Other(
                    "IMFMediaBuffer::Lock returned null".into(),
                ));
            }

            // MFVideoFormat_RGB32 uses bottom-up DIB scanlines by default on Windows MFTs.
            for row in 0..h_usize {
                let src_row = h_usize - 1 - row;
                let src = fitted.as_ptr().add(src_row * row_bytes);
                let dst = data_ptr.add(row * row_bytes);
                std::ptr::copy_nonoverlapping(src, dst, row_bytes);
            }

            buffer.Unlock()?;
            buffer.SetCurrentLength(total_bytes as u32)?;

            let sample: IMFSample = MFCreateSample()?;
            sample.AddBuffer(&buffer)?;

            let raw_time_100ns = (elapsed.as_nanos() / 100) as i64;
            let sample_time_100ns =
                if let Some((prev_sample, prev_time)) = self.pending_sample.take() {
                    let cur_time = raw_time_100ns.max(prev_time + 10_000);
                    let dur_100ns = (cur_time - prev_time).max(10_000);
                    prev_sample.SetSampleDuration(dur_100ns)?;
                    self.sink_writer
                        .WriteSample(self.stream_index, &prev_sample)?;
                    cur_time
                } else {
                    raw_time_100ns.max(0)
                };
            sample.SetSampleTime(sample_time_100ns)?;
            self.pending_sample = Some((sample, sample_time_100ns));
        }

        self.frames += 1;
        Ok(())
    }

    /// Writes interleaved 16-bit little-endian PCM stereo audio frames into the AAC stream.
    pub fn push_audio_pcm(&mut self, pcm_bytes: &[u8]) -> Result<()> {
        let Some(audio_idx) = self.audio_stream_index else {
            return Ok(());
        };
        let block_align = (self.audio_channels.max(1) as usize) * 2;
        let frames = pcm_bytes.len() / block_align;
        if frames == 0 {
            return Ok(());
        }
        let byte_len = frames * block_align;
        let sr = self.audio_sample_rate.max(1) as u64;
        let sample_time_100ns = ((self.audio_samples_written * 10_000_000) / sr) as i64;
        let dur_100ns = (((frames as u64) * 10_000_000) / sr).max(1) as i64;

        unsafe {
            let buffer: IMFMediaBuffer = MFCreateMemoryBuffer(byte_len as u32)?;
            let mut data_ptr: *mut u8 = std::ptr::null_mut();
            buffer.Lock(&mut data_ptr, None, None)?;
            if data_ptr.is_null() {
                let _ = buffer.Unlock();
                return Err(CaptureError::Other(
                    "audio IMFMediaBuffer::Lock returned null".into(),
                ));
            }
            std::ptr::copy_nonoverlapping(pcm_bytes.as_ptr(), data_ptr, byte_len);
            buffer.Unlock()?;
            buffer.SetCurrentLength(byte_len as u32)?;

            let sample: IMFSample = MFCreateSample()?;
            sample.AddBuffer(&buffer)?;
            sample.SetSampleTime(sample_time_100ns)?;
            sample.SetSampleDuration(dur_100ns)?;
            self.sink_writer.WriteSample(audio_idx, &sample)?;
        }

        self.audio_samples_written += frames as u64;
        Ok(())
    }

    fn fit_bgra<'a>(&self, img: &'a CapturedImage) -> Result<Cow<'a, [u8]>> {
        if img.width == self.width && img.height == self.height {
            return Ok(Cow::Borrowed(&img.bgra));
        }
        let rgba = img.to_rgba();
        let src_buf = ImageBuffer::<Rgba<u8>, Vec<u8>>::from_raw(img.width, img.height, rgba)
            .ok_or_else(|| CaptureError::Other("invalid MP4 frame buffer dimensions".into()))?;
        let resized =
            image::imageops::resize(&src_buf, self.width, self.height, FilterType::Triangle);
        let mut bgra = resized.into_raw();
        for px in bgra.as_chunks_mut::<4>().0 {
            px.swap(0, 2);
            px[3] = 255;
        }
        Ok(Cow::Owned(bgra))
    }

    /// Finalizes the MP4 container and flushes the H.264 stream to disk.
    pub fn finish(mut self) -> Result<usize> {
        let count = self.frames;
        unsafe {
            if let Some((last_sample, _)) = self.pending_sample.take() {
                let nominal_dur_100ns = (10_000_000_i64 / (self.fps as i64)).max(100_000);
                last_sample.SetSampleDuration(nominal_dur_100ns)?;
                self.sink_writer
                    .WriteSample(self.stream_index, &last_sample)?;
            }
            self.sink_writer.Finalize()?;
            if self.mf_started {
                let _ = MFShutdown();
                self.mf_started = false;
            }
        }
        Ok(count)
    }
}

impl Drop for Mp4Recorder {
    fn drop(&mut self) {
        if self.mf_started {
            unsafe {
                let _ = MFShutdown();
            }
            self.mf_started = false;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encodes_multi_frame_h264_mp4_cleanly() {
        let temp = std::env::temp_dir().join("pixpin_test_h264_rec.mp4");
        let _ = std::fs::remove_file(&temp);

        let mut rec = Mp4Recorder::create(&temp, 64, 64, 15, 640).expect("create Mp4Recorder");
        for i in 0..6u32 {
            let color = [((i * 40) & 255) as u8, 120, 220, 255];
            let img = CapturedImage::new_filled(64, 64, color).unwrap();
            rec.push_frame(&img, Duration::from_millis((i as u64) * 66))
                .expect("push MP4 frame");
        }
        let frames = rec.finish().expect("finish Mp4Recorder");
        assert_eq!(frames, 6);

        let bytes = std::fs::read(&temp).expect("read encoded MP4");
        assert!(
            bytes.len() > 1024,
            "expected MP4 > 1024 bytes, got {}",
            bytes.len()
        );
        assert!(
            bytes.windows(4).any(|w| w == b"ftyp"),
            "expected ISO BMFF ftyp box in MP4 output"
        );
        let _ = std::fs::remove_file(&temp);
    }

    #[test]
    fn encodes_h264_mp4_with_aac_audio_stream() {
        let temp = std::env::temp_dir().join("pixpin_test_h264_aac_rec.mp4");
        let _ = std::fs::remove_file(&temp);

        let aopts = Mp4AudioOptions::default();
        let mut rec = Mp4Recorder::create_with_audio(&temp, 64, 64, 15, 640, Some(aopts))
            .expect("create Mp4Recorder with audio");
        assert!(
            rec.has_audio_stream(),
            "expected AAC audio stream on desktop Windows"
        );

        // Push 6 frames (~400ms) + 400ms of 440Hz stereo PCM.
        let frames_per_tick = (aopts.sample_rate as usize) / 15;
        let mut phase = 0.0_f32;
        for i in 0..6u32 {
            let color = [((i * 40) & 255) as u8, 150, 210, 255];
            let img = CapturedImage::new_filled(64, 64, color).unwrap();
            rec.push_frame(&img, Duration::from_millis((i as u64) * 66))
                .expect("push MP4 video frame");

            let mut pcm = Vec::with_capacity(frames_per_tick * 4);
            for _ in 0..frames_per_tick {
                let s = (phase.sin() * 6000.0) as i16;
                pcm.extend_from_slice(&s.to_le_bytes());
                pcm.extend_from_slice(&s.to_le_bytes());
                phase += std::f32::consts::TAU * 440.0 / aopts.sample_rate as f32;
            }
            rec.push_audio_pcm(&pcm).expect("push MP4 audio PCM");
        }

        let frames = rec.finish().expect("finish MP4+AAC");
        assert_eq!(frames, 6);

        let bytes = std::fs::read(&temp).expect("read MP4+AAC output");
        assert!(bytes.windows(4).any(|w| w == b"ftyp"));
        assert!(
            bytes.windows(4).any(|w| w == b"mp4a"),
            "expected mp4a AAC sample entry box in MP4 output"
        );
        let _ = std::fs::remove_file(&temp);
    }

    fn parse_mvhd_duration_ms(mp4_bytes: &[u8]) -> Option<u64> {
        let pos = mp4_bytes.windows(4).position(|w| w == b"mvhd")?;
        let body = mp4_bytes.get(pos + 4..)?;
        let version = *body.first()?;
        if version == 0 && body.len() >= 20 {
            let timescale = u32::from_be_bytes(body[12..16].try_into().ok()?) as u64;
            let duration = u32::from_be_bytes(body[16..20].try_into().ok()?) as u64;
            return (timescale > 0).then(|| (duration * 1000) / timescale);
        } else if version == 1 && body.len() >= 32 {
            let timescale = u32::from_be_bytes(body[20..24].try_into().ok()?) as u64;
            let duration = u64::from_be_bytes(body[24..32].try_into().ok()?);
            return (timescale > 0).then(|| (duration * 1000) / timescale);
        }
        None
    }

    #[test]
    fn mp4_preserves_wall_clock_duration_when_capture_is_slower_than_target_fps() {
        let temp = std::env::temp_dir().join("flashpin_test_vfr_duration.mp4");
        let _ = std::fs::remove_file(&temp);

        // Configured at 24fps, but frames actually arrive every 200ms (~5fps real capture rate).
        let mut rec = Mp4Recorder::create(&temp, 64, 64, 24, 640).expect("create Mp4Recorder");
        for i in 0..6u64 {
            let img =
                CapturedImage::new_filled(64, 64, [((i * 35) & 255) as u8, 130, 210, 255]).unwrap();
            rec.push_frame(&img, Duration::from_millis(i * 200))
                .expect("push VFR MP4 frame");
        }
        let frames = rec.finish().expect("finish VFR MP4");
        assert_eq!(frames, 6);

        let bytes = std::fs::read(&temp).expect("read VFR MP4");
        let _ = std::fs::remove_file(&temp);
        let dur_ms = parse_mvhd_duration_ms(&bytes).expect("parse mvhd box");
        assert!(
            (950..=1150).contains(&dur_ms),
            "expected ~1041ms MP4 duration (1:1 real-time), got {dur_ms}ms"
        );
    }
}
