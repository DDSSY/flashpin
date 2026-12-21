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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct DirtyRect {
    left: u32,
    top: u32,
    width: u32,
    height: u32,
}

/// Computes the minimal bounding box of pixels whose RGB values differ by more than `threshold`.
/// Returns `None` when the two equal-sized RGBA buffers match everywhere within `threshold`.
fn compute_dirty_rect(prev: &RgbaImage, curr: &RgbaImage, threshold: u8) -> Option<DirtyRect> {
    let (w, h) = prev.dimensions();
    if curr.dimensions() != (w, h) || w == 0 || h == 0 {
        return Some(DirtyRect {
            left: 0,
            top: 0,
            width: curr.width(),
            height: curr.height(),
        });
    }

    let prev_raw = prev.as_raw();
    let curr_raw = curr.as_raw();
    let stride = (w as usize) * 4;
    let thr = threshold as i16;

    let mut min_x = w;
    let mut min_y = h;
    let mut max_x = 0u32;
    let mut max_y = 0u32;
    let mut any_diff = false;

    for y in 0..h {
        let row_off = (y as usize) * stride;
        let pr = &prev_raw[row_off..row_off + stride];
        let cr = &curr_raw[row_off..row_off + stride];
        if pr == cr {
            continue;
        }
        let mut row_min = w;
        let mut row_max = 0u32;
        for x in 0..w {
            let i = (x as usize) * 4;
            let dr = (pr[i] as i16 - cr[i] as i16).abs();
            let dg = (pr[i + 1] as i16 - cr[i + 1] as i16).abs();
            let db = (pr[i + 2] as i16 - cr[i + 2] as i16).abs();
            if dr > thr || dg > thr || db > thr {
                if x < row_min {
                    row_min = x;
                }
                row_max = x;
            }
        }
        if row_min < w {
            any_diff = true;
            if y < min_y {
                min_y = y;
            }
            max_y = y;
            if row_min < min_x {
                min_x = row_min;
            }
            if row_max > max_x {
                max_x = row_max;
            }
        }
    }

    if !any_diff {
        None
    } else {
        Some(DirtyRect {
            left: min_x,
            top: min_y,
            width: max_x - min_x + 1,
            height: max_y - min_y + 1,
        })
    }
}

/// Builds a cropped delta RGBA frame with unchanged pixels masked to transparent (alpha = 0)
/// so GIF89a `DisposalMethod::Keep` keeps previous pixels intact while shrinking LZW payload.
fn build_delta_subframe(prev: &RgbaImage, curr: &RgbaImage, dirty: DirtyRect) -> RgbaImage {
    let w = prev.width() as usize;
    let dw = dirty.width as usize;
    let dh = dirty.height as usize;
    let prev_raw = prev.as_raw();
    let curr_raw = curr.as_raw();
    let mut out = vec![0u8; dw * dh * 4];

    for dy in 0..dh {
        let sy = dirty.top as usize + dy;
        let src_row_base = (sy * w + dirty.left as usize) * 4;
        let dst_row_base = dy * dw * 4;
        for dx in 0..dw {
            let si = src_row_base + dx * 4;
            let di = dst_row_base + dx * 4;
            let dr = (prev_raw[si] as i16 - curr_raw[si] as i16).abs();
            let dg = (prev_raw[si + 1] as i16 - curr_raw[si + 1] as i16).abs();
            let db = (prev_raw[si + 2] as i16 - curr_raw[si + 2] as i16).abs();
            if dr > 2 || dg > 2 || db > 2 {
                out[di] = curr_raw[si];
                out[di + 1] = curr_raw[si + 1];
                out[di + 2] = curr_raw[si + 2];
                out[di + 3] = 255;
            }
            // Unchanged pixels remain `[0, 0, 0, 0]` (transparent).
        }
    }

    ImageBuffer::from_raw(dirty.width, dirty.height, out).expect("delta subframe size matches")
}

/// Streaming animated GIF encoder with automatic resolution capping, dirty-rect delta
/// compression, and real-time wall-clock delay pacing.
pub struct GifRecorder {
    encoder: GifEncoder<BufWriter<File>>,
    max_width: u32,
    frame_count: usize,
    encoded_frame_count: usize,
    pending_timed: Option<PendingTimedGifFrame>,
    prev_canvas: Option<RgbaImage>,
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
            encoded_frame_count: 0,
            pending_timed: None,
            prev_canvas: None,
            delay_carry_ms: 0,
        })
    }

    pub fn frame_count(&self) -> usize {
        self.frame_count
    }

    pub fn encoded_frame_count(&self) -> usize {
        self.encoded_frame_count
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

    fn emit_canvas(&mut self, buf: RgbaImage, delay_ms: u32) -> Result<()> {
        let delay = Delay::from_numer_denom_ms(delay_ms.max(20), 1);
        let frame = if let Some(ref prev) = self.prev_canvas {
            if prev.dimensions() == buf.dimensions() {
                if let Some(dirty) = compute_dirty_rect(prev, &buf, 2) {
                    let full_area = (buf.width() as u64) * (buf.height() as u64);
                    let dirty_area = (dirty.width as u64) * (dirty.height as u64);
                    if dirty_area * 100 <= full_area * 80 {
                        let sub = build_delta_subframe(prev, &buf, dirty);
                        Frame::from_parts(sub, dirty.left, dirty.top, delay)
                    } else {
                        Frame::from_parts(buf.clone(), 0, 0, delay)
                    }
                } else {
                    // Completely identical frame emitted directly (e.g. non-timed push_frame).
                    let px = ImageBuffer::from_pixel(1, 1, Rgba([0, 0, 0, 0]));
                    Frame::from_parts(px, 0, 0, delay)
                }
            } else {
                Frame::from_parts(buf.clone(), 0, 0, delay)
            }
        } else {
            Frame::from_parts(buf.clone(), 0, 0, delay)
        };

        self.encoder.encode_frame(frame)?;
        self.prev_canvas = Some(buf);
        self.encoded_frame_count += 1;
        Ok(())
    }

    /// Encodes one captured BGRA8 frame with `delay_ms` duration.
    pub fn push_frame(&mut self, img: &CapturedImage, delay_ms: u16) -> Result<()> {
        if img.width == 0 || img.height == 0 {
            return Ok(());
        }
        let buf = self.prepare_rgba_buf(img)?;
        self.emit_canvas(buf, delay_ms.max(20) as u32)?;
        self.frame_count += 1;
        Ok(())
    }

    /// Buffers the captured frame with its active wall-clock timestamp `elapsed`,
    /// emitting the previous frame with the true elapsed delta quantized to GIF89a 10ms ticks
    /// with sub-10ms error carry so playback speed stays 1:1 with real time.
    /// Identical consecutive frames are merged by extending the pending frame's duration.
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
        if let Some(prev) = self.pending_timed.as_ref() {
            if prev.buf.dimensions() == buf.dimensions()
                && compute_dirty_rect(&prev.buf, &buf, 2).is_none()
            {
                // Keep the earlier frame pending so its delay naturally covers the static span.
                self.frame_count += 1;
                return Ok(());
            }
        }
        if let Some(prev) = self.pending_timed.take() {
            let raw_dt = cur_ms.saturating_sub(prev.elapsed_ms).max(1);
            let delay_ms = self.quantize_delay_ms(raw_dt);
            self.emit_canvas(prev.buf, delay_ms)?;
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

    /// Finalizes the GIF file and returns total captured frames.
    pub fn finish(mut self) -> Result<usize> {
        if let Some(last) = self.pending_timed.take() {
            self.emit_canvas(last.buf, last.fallback_ms.max(20) as u32)?;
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

    fn make_frame_with_box(w: u32, h: u32, bx: u32, by: u32, color: [u8; 4]) -> CapturedImage {
        let mut bgra = vec![240u8; (w * h * 4) as usize];
        for y in 0..h {
            for x in 0..w {
                let i = ((y * w + x) * 4) as usize;
                // Subtle gradient background so naive full-frame encoding actually works hard.
                bgra[i] = ((x * 200) / w.max(1)) as u8;
                bgra[i + 1] = ((y * 180) / h.max(1)) as u8;
                bgra[i + 2] = 60;
                bgra[i + 3] = 255;
            }
        }
        for y in by..(by + 16).min(h) {
            for x in bx..(bx + 16).min(w) {
                let i = ((y * w + x) * 4) as usize;
                bgra[i..i + 4].copy_from_slice(&color);
            }
        }
        CapturedImage::new(w, h, bgra).unwrap()
    }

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

    #[test]
    fn dirty_rect_delta_shrinks_mostly_static_gif_and_merges_duplicates() {
        let delta_path = std::env::temp_dir().join(format!(
            "flashpin_gif_delta_test_{}.gif",
            std::process::id()
        ));
        let full_path =
            std::env::temp_dir().join(format!("flashpin_gif_full_test_{}.gif", std::process::id()));

        let mut rec = GifRecorder::new(&delta_path, 320).unwrap();
        let mut raw_encoder =
            GifEncoder::new_with_speed(BufWriter::new(File::create(&full_path).unwrap()), 10);
        raw_encoder.set_repeat(Repeat::Infinite).unwrap();

        let frames = [
            (
                0_u64,
                make_frame_with_box(240, 160, 20, 20, [20, 20, 240, 255]),
            ),
            (
                100,
                make_frame_with_box(240, 160, 20, 20, [20, 20, 240, 255]),
            ), // duplicate
            (
                200,
                make_frame_with_box(240, 160, 40, 20, [20, 20, 240, 255]),
            ),
            (
                300,
                make_frame_with_box(240, 160, 60, 20, [20, 20, 240, 255]),
            ),
            (
                400,
                make_frame_with_box(240, 160, 60, 20, [20, 20, 240, 255]),
            ), // duplicate
            (
                500,
                make_frame_with_box(240, 160, 80, 20, [20, 20, 240, 255]),
            ),
        ];

        for (ms, img) in &frames {
            rec.push_frame_at(img, Duration::from_millis(*ms), 100)
                .unwrap();
            let rgba = ImageBuffer::from_raw(img.width, img.height, img.to_rgba()).unwrap();
            raw_encoder
                .encode_frame(Frame::from_parts(
                    rgba,
                    0,
                    0,
                    Delay::from_numer_denom_ms(100, 1),
                ))
                .unwrap();
        }
        drop(raw_encoder);
        let captured = rec.frame_count();
        let encoded = rec.encoded_frame_count();
        let total = rec.finish().unwrap();

        assert_eq!(captured, 6);
        assert_eq!(total, 6);
        // 2 duplicate frames merged, so only 4 frames (including final flush) are encoded.
        assert_eq!(encoded, 3); // 3 emitted before finish(); finish emits the 4th.

        let delta_size = std::fs::metadata(&delta_path).unwrap().len();
        let full_size = std::fs::metadata(&full_path).unwrap().len();

        let decoder =
            GifDecoder::new(std::io::BufReader::new(File::open(&delta_path).unwrap())).unwrap();
        let decoded = decoder.into_frames().collect_frames().unwrap();
        assert_eq!(decoded.len(), 4);
        let total_ms: u32 = decoded
            .iter()
            .map(|fr| {
                let (num, den) = fr.delay().numer_denom_ms();
                num / den.max(1)
            })
            .sum();
        assert_eq!(total_ms, 600);

        let _ = std::fs::remove_file(&delta_path);
        let _ = std::fs::remove_file(&full_path);

        assert!(
            delta_size < full_size,
            "expected dirty-rect GIF ({delta_size} B) < full-frame GIF ({full_size} B)"
        );
    }
}
