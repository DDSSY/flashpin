use std::io::{Read, Write};
use std::path::Path;

use image::{DynamicImage, ImageBuffer, Rgba};

use crate::{CaptureError, Rect, Result};

/// Raw captured image in BGRA8 pixel format (4 bytes per pixel, tightly packed).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CapturedImage {
    pub width: u32,
    pub height: u32,
    pub bgra: Vec<u8>,
}

impl CapturedImage {
    pub fn new(width: u32, height: u32, bgra: Vec<u8>) -> Result<Self> {
        let expected = (width as usize)
            .checked_mul(height as usize)
            .and_then(|px| px.checked_mul(4))
            .ok_or_else(|| CaptureError::Other("image dimensions overflow".into()))?;
        if bgra.len() != expected {
            return Err(CaptureError::Other(format!(
                "buffer size mismatch: expected {expected} bytes, got {}",
                bgra.len()
            )));
        }
        Ok(Self {
            width,
            height,
            bgra,
        })
    }

    pub fn new_filled(width: u32, height: u32, bgra_pixel: [u8; 4]) -> Result<Self> {
        let total_px = (width as usize)
            .checked_mul(height as usize)
            .ok_or_else(|| CaptureError::Other("image dimensions overflow".into()))?;
        let mut bgra = Vec::with_capacity(total_px * 4);
        for _ in 0..total_px {
            bgra.extend_from_slice(&bgra_pixel);
        }
        Ok(Self {
            width,
            height,
            bgra,
        })
    }

    /// Converts tightly packed BGRA8 pixels to RGBA8.
    pub fn to_rgba(&self) -> Vec<u8> {
        let mut rgba = self.bgra.clone();
        swap_red_blue(&mut rgba);
        rgba
    }

    /// Creates a `CapturedImage` from tightly packed RGBA8 pixels.
    pub fn from_rgba(width: u32, height: u32, mut rgba: Vec<u8>) -> Result<Self> {
        swap_red_blue(&mut rgba);
        Self::new(width, height, rgba)
    }

    /// Crops a sub-rectangle within `[0, width) x [0, height)`.
    pub fn crop(&self, rect: Rect) -> Result<Self> {
        let bounds = Rect::new(0, 0, self.width as i32, self.height as i32);
        if !rect.is_valid() || !bounds.contains_rect(rect) {
            return Err(CaptureError::InvalidRect(rect));
        }

        let w = rect.width as usize;
        let h = rect.height as usize;
        let src_stride = self.width as usize * 4;
        let dst_stride = w * 4;
        let mut out = vec![0u8; h * dst_stride];

        for row in 0..h {
            let src_y = rect.y as usize + row;
            let src_start = src_y * src_stride + rect.x as usize * 4;
            let dst_start = row * dst_stride;
            out[dst_start..dst_start + dst_stride]
                .copy_from_slice(&self.bgra[src_start..src_start + dst_stride]);
        }

        Ok(Self {
            width: rect.width as u32,
            height: rect.height as u32,
            bgra: out,
        })
    }

    /// Copies `src` onto `self` at `(dst_x, dst_y)`, clipping cleanly to destination bounds.
    pub fn blit_at(&mut self, src: &Self, dst_x: i32, dst_y: i32) {
        let dst_bounds = Rect::new(0, 0, self.width as i32, self.height as i32);
        let placed = Rect::new(dst_x, dst_y, src.width as i32, src.height as i32);
        let Some(inter) = dst_bounds.intersect(placed) else {
            return;
        };

        let copy_w = inter.width as usize * 4;
        let src_x0 = (inter.x - dst_x) as usize * 4;
        let src_y0 = (inter.y - dst_y) as usize;
        let dst_x0 = inter.x as usize * 4;
        let dst_y0 = inter.y as usize;
        let src_stride = src.width as usize * 4;
        let dst_stride = self.width as usize * 4;

        for row in 0..inter.height as usize {
            let s_off = (src_y0 + row) * src_stride + src_x0;
            let d_off = (dst_y0 + row) * dst_stride + dst_x0;
            self.bgra[d_off..d_off + copy_w].copy_from_slice(&src.bgra[s_off..s_off + copy_w]);
        }
    }

    /// Saves the captured image as PNG, JPEG, or BMP inferred from `path` extension.
    pub fn save_image(&self, path: &Path) -> Result<()> {
        let ext = path
            .extension()
            .and_then(|s| s.to_str())
            .unwrap_or("png")
            .to_ascii_lowercase();
        if ext == "jpg" || ext == "jpeg" {
            if let Some(parent) = path.parent() {
                if !parent.as_os_str().is_empty() {
                    std::fs::create_dir_all(parent)?;
                }
            }
            let rgba = self.to_rgba();
            let buf: ImageBuffer<Rgba<u8>, Vec<u8>> =
                ImageBuffer::from_raw(self.width, self.height, rgba).ok_or_else(|| {
                    CaptureError::Other("failed to construct RGBA image buffer".into())
                })?;
            DynamicImage::ImageRgba8(buf).to_rgb8().save(path)?;
            return Ok(());
        }
        self.save_png(path)
    }

    /// Saves the captured image as a PNG file (or BMP if `.bmp`).
    pub fn save_png(&self, path: &Path) -> Result<()> {
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent)?;
            }
        }
        let rgba = self.to_rgba();
        let buf: ImageBuffer<Rgba<u8>, Vec<u8>> =
            ImageBuffer::from_raw(self.width, self.height, rgba).ok_or_else(|| {
                CaptureError::Other("failed to construct RGBA image buffer".into())
            })?;
        buf.save(path)?;
        Ok(())
    }

    /// Rotates image 90 degrees clockwise.
    pub fn rotate_90_cw(&self) -> Self {
        let w = self.width as usize;
        let h = self.height as usize;
        let mut out = vec![0u8; w * h * 4];
        for y in 0..h {
            for x in 0..w {
                let src = (y * w + x) * 4;
                let nx = h - 1 - y;
                let ny = x;
                let dst = (ny * h + nx) * 4;
                out[dst..dst + 4].copy_from_slice(&self.bgra[src..src + 4]);
            }
        }
        Self {
            width: self.height,
            height: self.width,
            bgra: out,
        }
    }

    /// Rotates image 90 degrees counter-clockwise.
    pub fn rotate_90_ccw(&self) -> Self {
        let w = self.width as usize;
        let h = self.height as usize;
        let mut out = vec![0u8; w * h * 4];
        for y in 0..h {
            for x in 0..w {
                let src = (y * w + x) * 4;
                let nx = y;
                let ny = w - 1 - x;
                let dst = (ny * h + nx) * 4;
                out[dst..dst + 4].copy_from_slice(&self.bgra[src..src + 4]);
            }
        }
        Self {
            width: self.height,
            height: self.width,
            bgra: out,
        }
    }

    /// Mirrors image horizontally (left ↔ right).
    pub fn flip_horizontal(&self) -> Self {
        let w = self.width as usize;
        let h = self.height as usize;
        let mut out = vec![0u8; w * h * 4];
        for y in 0..h {
            for x in 0..w {
                let src = (y * w + x) * 4;
                let dst = (y * w + (w - 1 - x)) * 4;
                out[dst..dst + 4].copy_from_slice(&self.bgra[src..src + 4]);
            }
        }
        Self {
            width: self.width,
            height: self.height,
            bgra: out,
        }
    }

    /// Mirrors image vertically (top ↔ bottom).
    pub fn flip_vertical(&self) -> Self {
        let w = self.width as usize;
        let h = self.height as usize;
        let stride = w * 4;
        let mut out = vec![0u8; stride * h];
        for y in 0..h {
            let src_off = y * stride;
            let dst_off = (h - 1 - y) * stride;
            out[dst_off..dst_off + stride].copy_from_slice(&self.bgra[src_off..src_off + stride]);
        }
        Self {
            width: self.width,
            height: self.height,
            bgra: out,
        }
    }

    /// Loads a PNG (or BMP/JPEG) file into a BGRA8 `CapturedImage`.
    pub fn from_file(path: &Path) -> Result<Self> {
        let img: DynamicImage = image::open(path)?;
        let rgba = img.to_rgba8();
        let (width, height) = rgba.dimensions();
        Self::from_rgba(width, height, rgba.into_raw())
    }

    /// Writes uncompressed BGRA8 pixels with a 12-byte `PXBG` header for instant IPC handoff.
    pub fn save_raw_bgra(&self, path: &Path) -> Result<()> {
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent)?;
            }
        }
        let mut file = std::fs::File::create(path)?;
        file.write_all(b"PXBG")?;
        file.write_all(&self.width.to_le_bytes())?;
        file.write_all(&self.height.to_le_bytes())?;
        file.write_all(&self.bgra)?;
        Ok(())
    }

    /// Reads an uncompressed `PXBG` raw image file written by [`Self::save_raw_bgra`].
    pub fn from_raw_bgra(path: &Path) -> Result<Self> {
        let mut file = std::fs::File::open(path)?;
        let mut hdr = [0u8; 12];
        file.read_exact(&mut hdr)?;
        if &hdr[0..4] != b"PXBG" {
            return Err(CaptureError::Other("invalid PXBG raw image magic".into()));
        }
        let width = u32::from_le_bytes([hdr[4], hdr[5], hdr[6], hdr[7]]);
        let height = u32::from_le_bytes([hdr[8], hdr[9], hdr[10], hdr[11]]);
        let expected = (width as usize)
            .checked_mul(height as usize)
            .and_then(|px| px.checked_mul(4))
            .ok_or_else(|| CaptureError::Other("raw image dimensions overflow".into()))?;
        let mut bgra = Vec::with_capacity(expected);
        file.read_to_end(&mut bgra)?;
        Self::new(width, height, bgra)
    }

    /// Loads either a fast `PXBG` raw BGRA file or a standard encoded image (`PNG`/`BMP`/`JPEG`).
    pub fn from_file_or_raw(path: &Path) -> Result<Self> {
        let mut magic = [0u8; 4];
        if let Ok(mut f) = std::fs::File::open(path) {
            if f.read_exact(&mut magic).is_ok() && &magic == b"PXBG" {
                return Self::from_raw_bgra(path);
            }
        }
        Self::from_file(path)
    }
}

fn swap_red_blue(pixels: &mut [u8]) {
    for px in pixels.as_chunks_mut::<4>().0 {
        px.swap(0, 2);
    }
}

/// Decodes IEEE-754 half-precision (`f16`) bits into `f32`.
#[inline]
pub fn f16_to_f32(bits: u16) -> f32 {
    let sign = ((bits >> 15) & 1) as u32;
    let exp = ((bits >> 10) & 0x1f) as u32;
    let mant = (bits & 0x03ff) as u32;
    let f_bits = if exp == 0 {
        if mant == 0 {
            sign << 31
        } else {
            let mut e = 127 - 14;
            let mut m = mant;
            while (m & 0x0400) == 0 {
                m <<= 1;
                e -= 1;
            }
            m &= 0x03ff;
            (sign << 31) | (e << 23) | (m << 13)
        }
    } else if exp == 0x1f {
        (sign << 31) | (0xff << 23) | (mant << 13)
    } else {
        (sign << 31) | ((exp + (127 - 15)) << 23) | (mant << 13)
    };
    f32::from_bits(f_bits)
}

#[inline]
fn linear_to_srgb_u8(val: f32) -> u8 {
    let v = val.clamp(0.0, 1.0);
    let srgb = if v <= 0.003_130_8 {
        v * 12.92
    } else {
        1.055 * v.powf(1.0 / 2.4) - 0.055
    };
    (srgb * 255.0).round().clamp(0.0, 255.0) as u8
}

/// Converts a Windows scRGB HDR `DXGI_FORMAT_R16G16B16A16_FLOAT` capture buffer into SDR `BGRA8`,
/// honoring the display's `sdr_white_nits` level while softly compressing HDR highlights above SDR white.
pub fn tonemap_rgba16f_to_bgra8(
    raw: &[u8],
    row_pitch: usize,
    width: u32,
    height: u32,
    sdr_white_nits: f32,
) -> Vec<u8> {
    let w = width as usize;
    let h = height as usize;
    let mut out = vec![0u8; w * h * 4];
    let sdr_scale = (sdr_white_nits / 80.0).max(1.0);

    let tonemap_chan = |linear: f32| -> u8 {
        let x = (linear / sdr_scale).max(0.0);
        let mapped = if x <= 0.85 {
            x
        } else {
            let excess = x - 0.85;
            0.85 + 0.15 * (excess / (0.15 + excess))
        };
        linear_to_srgb_u8(mapped)
    };

    for y in 0..h {
        let row_off = y * row_pitch;
        let row = &raw[row_off..];
        let dst_row = &mut out[y * w * 4..(y + 1) * w * 4];
        for x in 0..w {
            let p = x * 8;
            let r = f16_to_f32(u16::from_le_bytes([row[p], row[p + 1]]));
            let g = f16_to_f32(u16::from_le_bytes([row[p + 2], row[p + 3]]));
            let b = f16_to_f32(u16::from_le_bytes([row[p + 4], row[p + 5]]));
            let a = f16_to_f32(u16::from_le_bytes([row[p + 6], row[p + 7]]));

            let d = x * 4;
            dst_row[d] = tonemap_chan(b);
            dst_row[d + 1] = tonemap_chan(g);
            dst_row[d + 2] = tonemap_chan(r);
            dst_row[d + 3] = (a.clamp(0.0, 1.0) * 255.0).round() as u8;
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn f32_to_f16_bits(val: f32) -> u16 {
        let bits = val.to_bits();
        let sign = ((bits >> 31) & 1) as u16;
        let exp = ((bits >> 23) & 0xff) as i32 - 127 + 15;
        let mant = (bits & 0x7f_ffff) >> 13;
        if exp <= 0 {
            sign << 15
        } else if exp >= 0x1f {
            (sign << 15) | (0x1f << 10)
        } else {
            (sign << 15) | ((exp as u16) << 10) | (mant as u16)
        }
    }

    #[test]
    fn crop_and_png_roundtrip() {
        let mut img = CapturedImage::new_filled(4, 4, [10, 20, 30, 255]).unwrap();
        // Set pixel (2, 1) to BGRA (1, 2, 3, 255)
        let idx = (4 + 2) * 4;
        img.bgra[idx..idx + 4].copy_from_slice(&[1, 2, 3, 255]);

        let cropped = img.crop(Rect::new(1, 1, 2, 2)).unwrap();
        assert_eq!(cropped.width, 2);
        assert_eq!(cropped.height, 2);
        assert_eq!(&cropped.bgra[4..8], &[1, 2, 3, 255]);

        let tmp = std::env::temp_dir().join("pixpin_rs_capture_roundtrip.png");
        cropped.save_png(&tmp).unwrap();
        let loaded = CapturedImage::from_file(&tmp).unwrap();
        let _ = std::fs::remove_file(&tmp);
        assert_eq!(loaded, cropped);
    }

    #[test]
    fn rotate_and_flip_preserve_pixels_and_roundtrip() {
        let mut img = CapturedImage::new_filled(3, 2, [0, 0, 0, 255]).unwrap();
        // Top-left (0,0)=red, Top-right (2,0)=green, Bottom-left (0,1)=blue
        img.bgra[0..4].copy_from_slice(&[0, 0, 255, 255]);
        img.bgra[8..12].copy_from_slice(&[0, 255, 0, 255]);
        img.bgra[12..16].copy_from_slice(&[255, 0, 0, 255]);

        let cw = img.rotate_90_cw();
        assert_eq!((cw.width, cw.height), (2, 3));
        assert_eq!(cw.rotate_90_ccw(), img);
        assert_eq!(img.flip_horizontal().flip_horizontal(), img);
        assert_eq!(img.flip_vertical().flip_vertical(), img);
    }

    #[test]
    fn hdr_rgba16f_tonemaps_white_and_bright_highlights_cleanly() {
        // 2 pixels: pixel0 = SDR white at 240 nits (linear 3.0), pixel1 = bright highlight (linear 12.0)
        let mut raw = Vec::new();
        for linear in [3.0_f32, 12.0_f32] {
            for &ch in &[linear, linear, linear, 1.0_f32] {
                raw.extend_from_slice(&f32_to_f16_bits(ch).to_le_bytes());
            }
        }
        let bgra = tonemap_rgba16f_to_bgra8(&raw, 16, 2, 1, 240.0);
        assert!(bgra[0] >= 240 && bgra[1] >= 240 && bgra[2] >= 240);
        assert!(bgra[4] > bgra[0]);
        assert_eq!(bgra[3], 255);
    }

    #[test]
    fn raw_bgra_roundtrip_and_auto_detect() {
        let mut img = CapturedImage::new_filled(3, 2, [11, 22, 33, 255]).unwrap();
        img.bgra[0..4].copy_from_slice(&[200, 100, 50, 255]);
        let tmp = std::env::temp_dir().join("pixpin_rs_raw_roundtrip.bgra");
        img.save_raw_bgra(&tmp).unwrap();
        let loaded = CapturedImage::from_file_or_raw(&tmp).unwrap();
        let _ = std::fs::remove_file(&tmp);
        assert_eq!(loaded, img);
    }
}
