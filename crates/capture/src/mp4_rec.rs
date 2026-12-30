use std::borrow::Cow;
use std::path::PathBuf;
use std::time::Duration;

use image::imageops::FilterType;
use image::{ImageBuffer, Rgba};
use windows::core::{GUID, PCWSTR};
use windows::Win32::Media::MediaFoundation::{
    IMFAttributes, IMFMediaBuffer, IMFMediaType, IMFSample, IMFSinkWriter, MFAudioFormat_AAC,
    MFAudioFormat_PCM, MFCreateAttributes, MFCreateMediaType, MFCreateMemoryBuffer, MFCreateSample,
    MFCreateSinkWriterFromURL, MFMediaType_Audio, MFMediaType_Video, MFNominalRange_16_235,
    MFShutdown, MFStartup, MFVideoFormat_H264, MFVideoFormat_NV12, MFVideoFormat_RGB32,
    MFVideoInterlace_Progressive, MFVideoPrimaries_BT709, MFVideoTransFunc_709,
    MFVideoTransferMatrix_BT601, MFSTARTUP_NOSOCKET, MF_MT_AAC_PAYLOAD_TYPE,
    MF_MT_AUDIO_AVG_BYTES_PER_SECOND, MF_MT_AUDIO_BITS_PER_SAMPLE, MF_MT_AUDIO_BLOCK_ALIGNMENT,
    MF_MT_AUDIO_NUM_CHANNELS, MF_MT_AUDIO_SAMPLES_PER_SECOND, MF_MT_AVG_BITRATE,
    MF_MT_DEFAULT_STRIDE, MF_MT_FRAME_RATE, MF_MT_FRAME_SIZE, MF_MT_INTERLACE_MODE,
    MF_MT_MAJOR_TYPE, MF_MT_MAX_KEYFRAME_SPACING, MF_MT_MPEG2_PROFILE, MF_MT_PIXEL_ASPECT_RATIO,
    MF_MT_SUBTYPE, MF_MT_TRANSFER_FUNCTION, MF_MT_VIDEO_NOMINAL_RANGE, MF_MT_VIDEO_PRIMARIES,
    MF_MT_YUV_MATRIX, MF_READWRITE_ENABLE_HARDWARE_TRANSFORMS, MF_SINK_WRITER_DISABLE_THROTTLING,
    MF_VERSION,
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

struct Nv12ScaleCache {
    src_w: u32,
    src_h: u32,
    x0: Vec<usize>,
    x1: Vec<usize>,
    wx: Vec<u16>,
    y0: Vec<usize>,
    y1: Vec<usize>,
    wy: Vec<u16>,
}

/// Computes the even-pixel target encoding dimensions for `Mp4Recorder` and GPU NV12 scaling.
pub fn mp4_target_dimensions(src_width: u32, src_height: u32, max_width: u32) -> (u32, u32) {
    let (scaled_w, scaled_h) = if max_width > 0 && src_width > max_width {
        let ratio = max_width as f32 / src_width as f32;
        (
            max_width,
            ((src_height as f32 * ratio).round() as u32).max(16),
        )
    } else {
        (src_width, src_height)
    };
    ((scaled_w & !1).max(16), (scaled_h & !1).max(16))
}

/// Hardware/software H.264 MP4 encoder backed by Windows Media Foundation `IMFSinkWriter`.
pub struct Mp4Recorder {
    sink_writer: IMFSinkWriter,
    stream_index: u32,
    input_is_nv12: bool,
    scale_cache: Option<Nv12ScaleCache>,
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

        let (width, height) = mp4_target_dimensions(src_width, src_height, max_width);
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
            Ok((sink_writer, stream_index, input_is_nv12, audio_stream_index)) => {
                let aopts = audio.unwrap_or_default();
                Ok(Self {
                    sink_writer,
                    stream_index,
                    input_is_nv12,
                    scale_cache: None,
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

    unsafe fn build_video_input_type(
        subtype: &GUID,
        width: u32,
        height: u32,
        fps: u16,
        default_stride: Option<u32>,
    ) -> Result<IMFMediaType> {
        let in_type: IMFMediaType = MFCreateMediaType()?;
        in_type.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
        in_type.SetGUID(&MF_MT_SUBTYPE, subtype)?;
        in_type.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
        in_type.SetUINT64(&MF_MT_FRAME_SIZE, pack_u32_pair(width, height))?;
        in_type.SetUINT64(&MF_MT_FRAME_RATE, pack_u32_pair(fps as u32, 1))?;
        in_type.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, pack_u32_pair(1, 1))?;
        if let Some(stride) = default_stride {
            let _ = in_type.SetUINT32(&MF_MT_DEFAULT_STRIDE, stride);
            let _ = in_type.SetUINT32(&MF_MT_VIDEO_NOMINAL_RANGE, MFNominalRange_16_235.0 as u32);
            let _ = in_type.SetUINT32(&MF_MT_YUV_MATRIX, MFVideoTransferMatrix_BT601.0 as u32);
            let _ = in_type.SetUINT32(&MF_MT_VIDEO_PRIMARIES, MFVideoPrimaries_BT709.0 as u32);
            let _ = in_type.SetUINT32(&MF_MT_TRANSFER_FUNCTION, MFVideoTransFunc_709.0 as u32);
        }
        Ok(in_type)
    }

    unsafe fn init_writer(
        output_path: &std::path::Path,
        width: u32,
        height: u32,
        fps: u16,
        audio: Option<Mp4AudioOptions>,
    ) -> Result<(IMFSinkWriter, u32, bool, Option<u32>)> {
        let mut attrs: Option<IMFAttributes> = None;
        MFCreateAttributes(&mut attrs, 2)?;
        if let Some(ref a) = attrs {
            let _ = a.SetUINT32(&MF_READWRITE_ENABLE_HARDWARE_TRANSFORMS, 1);
            let _ = a.SetUINT32(&MF_SINK_WRITER_DISABLE_THROTTLING, 1);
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
        let bitrate = ((width as u64) * (height as u64) * (fps as u64) / 8)
            .clamp(1_000_000, 12_000_000) as u32;
        out_type.SetUINT32(&MF_MT_AVG_BITRATE, bitrate)?;
        out_type.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
        out_type.SetUINT64(&MF_MT_FRAME_SIZE, pack_u32_pair(width, height))?;
        out_type.SetUINT64(&MF_MT_FRAME_RATE, pack_u32_pair(fps as u32, 1))?;
        out_type.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, pack_u32_pair(1, 1))?;
        // eAVEncH264VProfile_Main = 77
        let _ = out_type.SetUINT32(&MF_MT_MPEG2_PROFILE, 77);
        // 2-second keyframe interval avoids 1s IDR bitrate spikes and stutter.
        let _ = out_type.SetUINT32(&MF_MT_MAX_KEYFRAME_SPACING, (fps as u32).max(15) * 2);
        let _ = out_type.SetUINT32(&MF_MT_VIDEO_NOMINAL_RANGE, MFNominalRange_16_235.0 as u32);
        let _ = out_type.SetUINT32(&MF_MT_YUV_MATRIX, MFVideoTransferMatrix_BT601.0 as u32);
        let _ = out_type.SetUINT32(&MF_MT_VIDEO_PRIMARIES, MFVideoPrimaries_BT709.0 as u32);
        let _ = out_type.SetUINT32(&MF_MT_TRANSFER_FUNCTION, MFVideoTransFunc_709.0 as u32);

        let stream_index = sink_writer.AddStream(&out_type)?;

        let nv12_type =
            Self::build_video_input_type(&MFVideoFormat_NV12, width, height, fps, Some(width))?;
        let input_is_nv12 = if sink_writer
            .SetInputMediaType(stream_index, &nv12_type, None)
            .is_ok()
        {
            true
        } else {
            let rgb_type =
                Self::build_video_input_type(&MFVideoFormat_RGB32, width, height, fps, None)?;
            sink_writer.SetInputMediaType(stream_index, &rgb_type, None)?;
            false
        };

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
        Ok((sink_writer, stream_index, input_is_nv12, audio_stream_index))
    }

    pub fn has_audio_stream(&self) -> bool {
        self.audio_stream_index.is_some()
    }

    pub fn is_nv12_input(&self) -> bool {
        self.input_is_nv12
    }

    pub fn output_dimensions(&self) -> (u32, u32) {
        (self.width, self.height)
    }

    pub fn frame_count(&self) -> usize {
        self.frames
    }

    pub fn output_path(&self) -> &std::path::Path {
        &self.output_path
    }

    /// Writes a pre-converted, tightly-packed GPU `NV12` frame directly into Media Foundation
    /// with zero CPU color conversion and zero CPU scaling.
    pub fn push_nv12_frame(
        &mut self,
        nv12_data: &[u8],
        width: u32,
        height: u32,
        elapsed: Duration,
    ) -> Result<()> {
        if !self.input_is_nv12 {
            return Err(CaptureError::Other(
                "Mp4Recorder is using RGB32 fallback, not NV12".into(),
            ));
        }
        if width != self.width || height != self.height {
            return Err(CaptureError::Other(format!(
                "NV12 frame size {width}x{height} does not match recorder {}x{}",
                self.width, self.height
            )));
        }
        let expected_bytes = ((self.width as usize) * (self.height as usize) * 3) / 2;
        if nv12_data.len() != expected_bytes {
            return Err(CaptureError::Other(format!(
                "NV12 buffer length {} != expected {expected_bytes}",
                nv12_data.len()
            )));
        }

        unsafe {
            let buffer: IMFMediaBuffer = MFCreateMemoryBuffer(expected_bytes as u32)?;
            let mut data_ptr: *mut u8 = std::ptr::null_mut();
            buffer.Lock(&mut data_ptr, None, None)?;
            if data_ptr.is_null() {
                let _ = buffer.Unlock();
                return Err(CaptureError::Other(
                    "IMFMediaBuffer::Lock returned null".into(),
                ));
            }
            std::ptr::copy_nonoverlapping(nv12_data.as_ptr(), data_ptr, expected_bytes);
            buffer.Unlock()?;
            buffer.SetCurrentLength(expected_bytes as u32)?;
            self.submit_video_buffer(&buffer, elapsed)?;
        }

        self.frames += 1;
        Ok(())
    }

    /// Encodes one captured BGRA frame at timestamp `elapsed` into the MP4 H.264 stream.
    pub fn push_frame(&mut self, img: &CapturedImage, elapsed: Duration) -> Result<()> {
        if self.input_is_nv12 {
            let w_usize = self.width as usize;
            let h_usize = self.height as usize;
            let total_bytes = (w_usize * h_usize * 3) / 2;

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

                let dst_slice = std::slice::from_raw_parts_mut(data_ptr, total_bytes);
                self.fill_nv12_from_bgra(img, dst_slice);

                buffer.Unlock()?;
                buffer.SetCurrentLength(total_bytes as u32)?;
                self.submit_video_buffer(&buffer, elapsed)?;
            }
        } else {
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
                self.submit_video_buffer(&buffer, elapsed)?;
            }
        }

        self.frames += 1;
        Ok(())
    }

    unsafe fn submit_video_buffer(
        &mut self,
        buffer: &IMFMediaBuffer,
        elapsed: Duration,
    ) -> Result<()> {
        let sample: IMFSample = MFCreateSample()?;
        sample.AddBuffer(buffer)?;

        let raw_time_100ns = (elapsed.as_nanos() / 100) as i64;
        let sample_time_100ns = if let Some((prev_sample, prev_time)) = self.pending_sample.take() {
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
        Ok(())
    }

    fn fill_nv12_from_bgra(&mut self, img: &CapturedImage, dst_nv12: &mut [u8]) {
        let w = self.width as usize;
        let h = self.height as usize;
        let (y_plane, uv_plane) = dst_nv12.split_at_mut(w * h);

        if img.width == self.width && img.height == self.height {
            write_nv12_direct(&img.bgra, w, h, y_plane, uv_plane);
            return;
        }

        let need_rebuild = self
            .scale_cache
            .as_ref()
            .is_none_or(|c| c.src_w != img.width || c.src_h != img.height);
        if need_rebuild {
            let src_w = img.width.max(1) as usize;
            let src_h = img.height.max(1) as usize;
            let mut x0 = Vec::with_capacity(w);
            let mut x1 = Vec::with_capacity(w);
            let mut wx = Vec::with_capacity(w);
            for dx in 0..w {
                let fx = ((dx as f32 + 0.5) * (src_w as f32 / w as f32) - 0.5)
                    .clamp(0.0, (src_w - 1) as f32);
                let ix0 = fx.floor() as usize;
                let ix1 = (ix0 + 1).min(src_w - 1);
                x0.push(ix0 * 4);
                x1.push(ix1 * 4);
                wx.push(((fx - ix0 as f32) * 256.0).round().clamp(0.0, 256.0) as u16);
            }
            let mut y0 = Vec::with_capacity(h);
            let mut y1 = Vec::with_capacity(h);
            let mut wy = Vec::with_capacity(h);
            for dy in 0..h {
                let fy = ((dy as f32 + 0.5) * (src_h as f32 / h as f32) - 0.5)
                    .clamp(0.0, (src_h - 1) as f32);
                let iy0 = fy.floor() as usize;
                let iy1 = (iy0 + 1).min(src_h - 1);
                y0.push(iy0);
                y1.push(iy1);
                wy.push(((fy - iy0 as f32) * 256.0).round().clamp(0.0, 256.0) as u16);
            }
            self.scale_cache = Some(Nv12ScaleCache {
                src_w: img.width,
                src_h: img.height,
                x0,
                x1,
                wx,
                y0,
                y1,
                wy,
            });
        }
        let cache = self.scale_cache.as_ref().unwrap();
        write_nv12_scaled(
            &img.bgra,
            img.width as usize,
            w,
            h,
            cache,
            y_plane,
            uv_plane,
        );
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

#[inline(always)]
fn rgb_to_y(r: i32, g: i32, b: i32) -> u8 {
    (((66 * r + 129 * g + 25 * b + 128) >> 8) + 16).clamp(16, 235) as u8
}

#[inline(always)]
fn rgb_to_uv(r: i32, g: i32, b: i32) -> (u8, u8) {
    let u = (((-38 * r - 74 * g + 112 * b + 128) >> 8) + 128).clamp(16, 240) as u8;
    let v = (((112 * r - 94 * g - 18 * b + 128) >> 8) + 128).clamp(16, 240) as u8;
    (u, v)
}

fn write_nv12_direct(src_bgra: &[u8], w: usize, h: usize, y_plane: &mut [u8], uv_plane: &mut [u8]) {
    let stride = w * 4;
    for y_pair in 0..(h / 2) {
        let sy0 = y_pair * 2;
        let src_row0 = &src_bgra[sy0 * stride..(sy0 + 1) * stride];
        let src_row1 = &src_bgra[(sy0 + 1) * stride..(sy0 + 2) * stride];
        let (y_top, y_rest) = y_plane[sy0 * w..].split_at_mut(w);
        let y_bot = &mut y_rest[..w];
        let uv_row = &mut uv_plane[y_pair * w..y_pair * w + w];

        for x_pair in 0..(w / 2) {
            let sx = x_pair * 8;
            let b00 = src_row0[sx] as i32;
            let g00 = src_row0[sx + 1] as i32;
            let r00 = src_row0[sx + 2] as i32;
            let b01 = src_row0[sx + 4] as i32;
            let g01 = src_row0[sx + 5] as i32;
            let r01 = src_row0[sx + 6] as i32;

            let b10 = src_row1[sx] as i32;
            let g10 = src_row1[sx + 1] as i32;
            let r10 = src_row1[sx + 2] as i32;
            let b11 = src_row1[sx + 4] as i32;
            let g11 = src_row1[sx + 5] as i32;
            let r11 = src_row1[sx + 6] as i32;

            let dx = x_pair * 2;
            y_top[dx] = rgb_to_y(r00, g00, b00);
            y_top[dx + 1] = rgb_to_y(r01, g01, b01);
            y_bot[dx] = rgb_to_y(r10, g10, b10);
            y_bot[dx + 1] = rgb_to_y(r11, g11, b11);

            let sr = (r00 + r01 + r10 + r11 + 2) >> 2;
            let sg = (g00 + g01 + g10 + g11 + 2) >> 2;
            let sb = (b00 + b01 + b10 + b11 + 2) >> 2;
            let (u, v) = rgb_to_uv(sr, sg, sb);
            uv_row[dx] = u;
            uv_row[dx + 1] = v;
        }
    }
}

#[inline(always)]
fn sample_bilinear_bgr(
    row_a: &[u8],
    row_b: &[u8],
    sx0: usize,
    sx1: usize,
    wx: u16,
    wy: u16,
) -> (i32, i32, i32) {
    let iwx = 256 - wx as i32;
    let wx = wx as i32;
    let iwy = 256 - wy as i32;
    let wy = wy as i32;
    let ch = |c: usize| -> i32 {
        let top = row_a[sx0 + c] as i32 * iwx + row_a[sx1 + c] as i32 * wx;
        let bot = row_b[sx0 + c] as i32 * iwx + row_b[sx1 + c] as i32 * wx;
        (top * iwy + bot * wy + 32_768) >> 16
    };
    (ch(0), ch(1), ch(2))
}

fn write_nv12_scaled(
    src_bgra: &[u8],
    src_w: usize,
    dst_w: usize,
    dst_h: usize,
    cache: &Nv12ScaleCache,
    y_plane: &mut [u8],
    uv_plane: &mut [u8],
) {
    let src_stride = src_w * 4;
    for y_pair in 0..(dst_h / 2) {
        let dy0 = y_pair * 2;
        let dy1 = dy0 + 1;
        let r0a = &src_bgra[cache.y0[dy0] * src_stride..(cache.y0[dy0] + 1) * src_stride];
        let r0b = &src_bgra[cache.y1[dy0] * src_stride..(cache.y1[dy0] + 1) * src_stride];
        let wy0 = cache.wy[dy0];
        let r1a = &src_bgra[cache.y0[dy1] * src_stride..(cache.y0[dy1] + 1) * src_stride];
        let r1b = &src_bgra[cache.y1[dy1] * src_stride..(cache.y1[dy1] + 1) * src_stride];
        let wy1 = cache.wy[dy1];

        let (y_top, y_rest) = y_plane[dy0 * dst_w..].split_at_mut(dst_w);
        let y_bot = &mut y_rest[..dst_w];
        let uv_row = &mut uv_plane[y_pair * dst_w..y_pair * dst_w + dst_w];

        for x_pair in 0..(dst_w / 2) {
            let dx = x_pair * 2;
            let (b00, g00, r00) =
                sample_bilinear_bgr(r0a, r0b, cache.x0[dx], cache.x1[dx], cache.wx[dx], wy0);
            let (b01, g01, r01) = sample_bilinear_bgr(
                r0a,
                r0b,
                cache.x0[dx + 1],
                cache.x1[dx + 1],
                cache.wx[dx + 1],
                wy0,
            );
            let (b10, g10, r10) =
                sample_bilinear_bgr(r1a, r1b, cache.x0[dx], cache.x1[dx], cache.wx[dx], wy1);
            let (b11, g11, r11) = sample_bilinear_bgr(
                r1a,
                r1b,
                cache.x0[dx + 1],
                cache.x1[dx + 1],
                cache.wx[dx + 1],
                wy1,
            );

            y_top[dx] = rgb_to_y(r00, g00, b00);
            y_top[dx + 1] = rgb_to_y(r01, g01, b01);
            y_bot[dx] = rgb_to_y(r10, g10, b10);
            y_bot[dx + 1] = rgb_to_y(r11, g11, b11);

            let sr = (r00 + r01 + r10 + r11 + 2) >> 2;
            let sg = (g00 + g01 + g10 + g11 + 2) >> 2;
            let sb = (b00 + b01 + b10 + b11 + 2) >> 2;
            let (u, v) = rgb_to_uv(sr, sg, sb);
            uv_row[dx] = u;
            uv_row[dx + 1] = v;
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

    #[test]
    fn nv12_converter_encodes_expected_bt601_levels() {
        // Pure white (255,255,255,255) in BGRA -> Y=235, U=128, V=128.
        let src = vec![255u8; 4 * 4 * 4];
        let mut y = vec![0u8; 16];
        let mut uv = vec![0u8; 8];
        write_nv12_direct(&src, 4, 4, &mut y, &mut uv);
        assert!(y.iter().all(|&v| v == 235));
        assert!(uv.iter().all(|&v| v == 128));
    }
}
