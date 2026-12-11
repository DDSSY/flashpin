use std::path::PathBuf;
use std::time::Duration;

use image::imageops::FilterType;
use image::{ImageBuffer, Rgba};
use windows::core::PCWSTR;
use windows::Win32::Media::MediaFoundation::{
    IMFAttributes, IMFMediaBuffer, IMFMediaType, IMFSample, IMFSinkWriter, MFCreateAttributes,
    MFCreateMediaType, MFCreateMemoryBuffer, MFCreateSample, MFCreateSinkWriterFromURL,
    MFMediaType_Video, MFShutdown, MFStartup, MFVideoFormat_H264, MFVideoFormat_RGB32,
    MFVideoInterlace_Progressive, MFSTARTUP_NOSOCKET, MF_MT_AVG_BITRATE, MF_MT_FRAME_RATE,
    MF_MT_FRAME_SIZE, MF_MT_INTERLACE_MODE, MF_MT_MAJOR_TYPE, MF_MT_MPEG2_PROFILE,
    MF_MT_PIXEL_ASPECT_RATIO, MF_MT_SUBTYPE, MF_READWRITE_ENABLE_HARDWARE_TRANSFORMS, MF_VERSION,
};

use crate::{CaptureError, CapturedImage, Result};

#[inline]
fn pack_u32_pair(high: u32, low: u32) -> u64 {
    ((high as u64) << 32) | (low as u64)
}

/// Hardware/software H.264 MP4 encoder backed by Windows Media Foundation `IMFSinkWriter`.
pub struct Mp4Recorder {
    sink_writer: IMFSinkWriter,
    stream_index: u32,
    width: u32,
    height: u32,
    fps: u16,
    frames: usize,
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

        let init_res = unsafe { Self::init_writer(&output_path, width, height, fps) };
        match init_res {
            Ok((sink_writer, stream_index)) => Ok(Self {
                sink_writer,
                stream_index,
                width,
                height,
                fps,
                frames: 0,
                output_path,
                mf_started: true,
            }),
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
    ) -> Result<(IMFSinkWriter, u32)> {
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
        sink_writer.BeginWriting()?;
        Ok((sink_writer, stream_index))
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

            let sample_time_100ns = (elapsed.as_nanos() / 100) as i64;
            let dur_100ns = (10_000_000_i64 / (self.fps as i64)).max(100_000);
            sample.SetSampleTime(sample_time_100ns)?;
            sample.SetSampleDuration(dur_100ns)?;

            self.sink_writer.WriteSample(self.stream_index, &sample)?;
        }

        self.frames += 1;
        Ok(())
    }

    fn fit_bgra(&self, img: &CapturedImage) -> Result<Vec<u8>> {
        if img.width == self.width && img.height == self.height {
            return Ok(img.bgra.clone());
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
        Ok(bgra)
    }

    /// Finalizes the MP4 container and flushes the H.264 stream to disk.
    pub fn finish(mut self) -> Result<usize> {
        let count = self.frames;
        unsafe {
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
}
