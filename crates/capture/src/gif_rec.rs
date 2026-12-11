use std::fs::File;
use std::io::BufWriter;
use std::path::Path;

use image::codecs::gif::{GifEncoder, Repeat};
use image::{imageops, Delay, Frame, ImageBuffer, Rgba};

use crate::{CaptureError, CapturedImage, Result};

/// Streaming animated GIF encoder with automatic resolution capping for smooth screen recording.
pub struct GifRecorder {
    encoder: GifEncoder<BufWriter<File>>,
    max_width: u32,
    frame_count: usize,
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
        })
    }

    pub fn frame_count(&self) -> usize {
        self.frame_count
    }

    /// Encodes one captured BGRA8 frame with `delay_ms` duration.
    pub fn push_frame(&mut self, img: &CapturedImage, delay_ms: u16) -> Result<()> {
        if img.width == 0 || img.height == 0 {
            return Ok(());
        }
        let rgba = img.to_rgba();
        let raw_buf: ImageBuffer<Rgba<u8>, Vec<u8>> =
            ImageBuffer::from_raw(img.width, img.height, rgba)
                .ok_or_else(|| CaptureError::Other("invalid frame buffer for GIF".into()))?;

        let resized_buf = if img.width > self.max_width {
            let new_h = ((img.height as f32 * (self.max_width as f32 / img.width as f32)).round()
                as u32)
                .max(1);
            imageops::resize(
                &raw_buf,
                self.max_width,
                new_h,
                imageops::FilterType::Triangle,
            )
        } else {
            raw_buf
        };

        let frame = Frame::from_parts(
            resized_buf,
            0,
            0,
            Delay::from_numer_denom_ms(delay_ms.max(20) as u32, 1),
        );
        self.encoder.encode_frame(frame)?;
        self.frame_count += 1;
        Ok(())
    }

    /// Finalizes the GIF file and returns total encoded frames.
    pub fn finish(self) -> Result<usize> {
        let count = self.frame_count;
        drop(self.encoder);
        Ok(count)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
}
