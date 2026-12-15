use std::fs::File;
use std::io::BufWriter;
use std::path::Path;
use std::time::Duration;

use image::codecs::gif::{GifEncoder, Repeat};
use image::{imageops, Delay, Frame, ImageBuffer, Rgba, RgbaImage};

use crate::{CaptureError, CapturedImage, Result};

struct PendingTimedGifFrame {
    buf: RgbaImage,
    elapsed_ms: u64,
    fallback_ms: u16,
}

/// Streaming animated GIF encoder with automatic resolution capping and real-time delay pacing.
pub struct GifRecorder {
    encoder: GifEncoder<BufWriter<File>>,
    max_width: u32,
    frame_count: usize,
    pending_timed: Option<PendingTimedGifFrame>,
    delay_carry_ms: i64,
}

impl GifRecorder {
    /// Creates a new looping GIF recorder writing to `path`, downscaling frames wider than `max_width`.
    pub fn new(path: &Path, max_width: u32) -> Result<Self> {
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent)?;
            }
        }
        let file = File::create(path)?;
        let mut encoder = GifEncoder::new_with_speed(BufWriter::new(file), 10);
        encoder.set_repeat(Repeat::Infinite)?;
        Ok(Self {
            encoder,
            max_width: max_width.max(120),
            frame_count: 0,
            pending_timed: None,
            delay_carry_ms: 0,
        })
    }

    pub fn frame_count(&self) -> usize {
        self.frame_count
    }

    fn prepare_rgba_buf(&self, img: &CapturedImage) -> Result<ImageBuffer<Rgba<u8>, Vec<u8>>> {
        let rgba = img.to_rgba();
        let raw_buf: ImageBuffer<Rgba<u8>, Vec<u8>> =
            ImageBuffer::from_raw(img.width, img.height, rgba)
                .ok_or_else(|| CaptureError::Other("invalid frame buffer for GIF".into()))?;

        if img.width > self.max_width {
            let new_h = ((img.height as f32 * (self.max_width as f32 / img.width as f32)).round()
                as u32)
                .max(1);
            Ok(imageops::resize(
                &raw_buf,
                self.max_width,
                new_h,
                imageops::FilterType::Triangle,
            ))
        } else {
            Ok(raw_buf)
        }
    }

    /// Encodes one captured BGRA8 frame with `delay_ms` duration.
    pub fn push_frame(&mut self, img: &CapturedImage, delay_ms: u16) -> Result<()> {
        if img.width == 0 || img.height == 0 {
            return Ok(());
        }
        let buf = self.prepare_rgba_buf(img)?;
        let frame = Frame::from_parts(
            buf,
            0,
            0,
            Delay::from_numer_denom_ms(delay_ms.max(20) as u32, 1),
        );
        self.encoder.encode_frame(frame)?;
        self.frame_count += 1;
        Ok(())
    }

    /// Buffers the captured frame with its active wall-clock timestamp `elapsed`,
    /// emitting the previous frame with the true elapsed delta quantized to GIF89a 10ms ticks
    /// with sub-10ms error carry so playback speed stays 1:1 with real time.
    pub fn push_frame_at(
        &mut self,
        img: &CapturedImage,
        elapsed: Duration,
        fallback_delay_ms: u16,
    ) -> Result<()> {
        if img.width == 0 || img.height == 0 {
            return Ok(());
        }
        let buf = self.prepare_rgba_buf(img)?;
        let cur_ms = elapsed.as_millis() as u64;
        if let Some(prev) = self.pending_timed.take() {
            let raw_dt = cur_ms.saturating_sub(prev.elapsed_ms).max(1);
            let delay_ms = self.quantize_delay_ms(raw_dt);
            let frame = Frame::from_parts(prev.buf, 0, 0, Delay::from_numer_denom_ms(delay_ms, 1));
            self.encoder.encode_frame(frame)?;
        }
        self.pending_timed = Some(PendingTimedGifFrame {
            buf,
            elapsed_ms: cur_ms,
            fallback_ms: fallback_delay_ms.max(20),
        });
        self.frame_count += 1;
        Ok(())
    }

    fn quantize_delay_ms(&mut self, raw_dt_ms: u64) -> u32 {
        let target = raw_dt_ms as i64 + self.delay_carry_ms;
        let quantized = (((target + 5) / 10) * 10).clamp(20, 60_000);
        self.delay_carry_ms = target - quantized;
        quantized as u32
    }

    /// Finalizes the GIF file and returns total encoded frames.
    pub fn finish(mut self) -> Result<usize> {
        if let Some(last) = self.pending_timed.take() {
            let frame = Frame::from_parts(
                last.buf,
                0,
                0,
                Delay::from_numer_denom_ms(last.fallback_ms.max(20) as u32, 1),
            );
            self.encoder.encode_frame(frame)?;
        }
        let count = self.frame_count;
        drop(self.encoder);
        Ok(count)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::codecs::gif::GifDecoder;
    use image::AnimationDecoder;

    #[test]
    fn encodes_multi_frame_gif89a_cleanly() {
        let path = std::env::temp_dir().join(format!("pixpin_gif_test_{}.gif", std::process::id()));
        let mut rec = GifRecorder::new(&path, 320).unwrap();
        for idx in 0..3u8 {
            let frame = CapturedImage::new_filled(160, 90, [idx * 70, 80, 200, 255]).unwrap();
            rec.push_frame(&frame, 100).unwrap();
        }
        assert_eq!(rec.frame_count(), 3);
        let total = rec.finish().unwrap();
        assert_eq!(total, 3);

        let bytes = std::fs::read(&path).unwrap();
        let _ = std::fs::remove_file(&path);
        assert!(bytes.starts_with(b"GIF89a"));
    }

    #[test]
    fn timed_gif_preserves_real_wall_clock_duration_without_speedup() {
        let path = std::env::temp_dir().join(format!(
            "flashpin_gif_timed_test_{}.gif",
            std::process::id()
        ));
        let mut rec = GifRecorder::new(&path, 320).unwrap();
        // Simulate 24fps nominal target (41ms fallback), but actual capture runs at ~185-215ms/frame.
        let stamps_ms = [0_u64, 184, 397, 581, 796, 1000];
        for (idx, &ms) in stamps_ms.iter().enumerate() {
            let frame =
                CapturedImage::new_filled(160, 90, [(idx as u8) * 40, 100, 220, 255]).unwrap();
            rec.push_frame_at(&frame, Duration::from_millis(ms), 41)
                .unwrap();
        }
        let total = rec.finish().unwrap();
        assert_eq!(total, 6);

        let f = File::open(&path).unwrap();
        let decoder = GifDecoder::new(std::io::BufReader::new(f)).unwrap();
        let frames = decoder.into_frames().collect_frames().unwrap();
        let _ = std::fs::remove_file(&path);
        assert_eq!(frames.len(), 6);

        let total_ms: u32 = frames
            .iter()
            .map(|fr| {
                let (num, den) = fr.delay().numer_denom_ms();
                num / den.max(1)
            })
            .sum();
        assert!(
            (980..=1100).contains(&total_ms),
            "expected ~1040ms total GIF delay, got {total_ms}ms"
        );
    }
}
