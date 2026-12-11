use capture::CapturedImage;
use windows::Win32::Foundation::SYSTEMTIME;
use windows::Win32::System::SystemInformation::GetLocalTime;

use crate::render::{blend_pixel_public, rasterize_gdi_text_mask};
use crate::RgbaColor;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum WatermarkMode {
    #[default]
    DiagonalTile,
    BottomRight,
    BottomLeft,
    Center,
}

impl WatermarkMode {
    pub const ALL: [Self; 4] = [
        Self::DiagonalTile,
        Self::BottomRight,
        Self::BottomLeft,
        Self::Center,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::DiagonalTile => "斜向平铺",
            Self::BottomRight => "右下角",
            Self::BottomLeft => "左下角",
            Self::Center => "居中",
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::DiagonalTile => "tile",
            Self::BottomRight => "bottom_right",
            Self::BottomLeft => "bottom_left",
            Self::Center => "center",
        }
    }

    pub fn from_str_lossy(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "bottom_right" | "br" => Self::BottomRight,
            "bottom_left" | "bl" => Self::BottomLeft,
            "center" | "mid" => Self::Center,
            _ => Self::DiagonalTile,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WatermarkOptions {
    pub enabled: bool,
    pub text: String,
    pub mode: WatermarkMode,
    pub opacity: u8,
    pub font_size: u32,
    pub color: RgbaColor,
}

impl Default for WatermarkOptions {
    fn default() -> Self {
        Self {
            enabled: false,
            text: "FlashPin · {date}".to_string(),
            mode: WatermarkMode::DiagonalTile,
            opacity: 22,
            font_size: 22,
            color: RgbaColor::new(15, 23, 42, 255),
        }
    }
}

/// Expands `{date}`, `{time}`, and `{datetime}` placeholders using explicit calendar fields.
pub fn expand_watermark_tokens(
    template: &str,
    year: u16,
    month: u16,
    day: u16,
    hour: u16,
    minute: u16,
) -> String {
    let date_s = format!("{year:04}-{month:02}-{day:02}");
    let time_s = format!("{hour:02}:{minute:02}");
    let datetime_s = format!("{date_s} {time_s}");
    template
        .replace("{datetime}", &datetime_s)
        .replace("{date}", &date_s)
        .replace("{time}", &time_s)
}

/// Expands `{date}`, `{time}`, and `{datetime}` placeholders using current Windows local wall-clock time.
pub fn expand_watermark_tokens_now(template: &str) -> String {
    let st: SYSTEMTIME = unsafe { GetLocalTime() };
    expand_watermark_tokens(template, st.wYear, st.wMonth, st.wDay, st.wHour, st.wMinute)
}

/// Composites a dynamic GDI-rasterized custom watermark onto `src` when `opts.enabled` is true.
pub fn apply_watermark(src: &CapturedImage, opts: &WatermarkOptions) -> CapturedImage {
    if !opts.enabled || src.width == 0 || src.height == 0 {
        return src.clone();
    }
    let resolved = expand_watermark_tokens_now(opts.text.trim());
    if resolved.trim().is_empty() {
        return src.clone();
    }

    let font_px = (opts.font_size as i32).clamp(12, 64);
    let Some((mask_w, mask_h, mask)) = rasterize_gdi_text_mask(&resolved, font_px, 500) else {
        return src.clone();
    };
    if mask_w <= 0 || mask_h <= 0 {
        return src.clone();
    }

    let mut out = src.clone();
    let opacity_scale = (opts.opacity.clamp(5, 100) as f32) / 100.0;

    match opts.mode {
        WatermarkMode::DiagonalTile => {
            let (rot_w, rot_h, rot_mask) = rotate_alpha_mask(&mask, mask_w, mask_h, -28.0);
            let step_x = rot_w + 110;
            let step_y = rot_h + 95;
            if step_x <= 0 || step_y <= 0 {
                return out;
            }
            let out_w = out.width as i32;
            let out_h = out.height as i32;
            let mut row = 0_i32;
            let mut y = -(rot_h / 2);
            while y < out_h + rot_h {
                let row_shift = if row % 2 != 0 { step_x / 2 } else { 0 };
                let mut x = -rot_w + row_shift;
                while x < out_w + rot_w {
                    stamp_alpha_mask(
                        &mut out,
                        x,
                        y,
                        rot_w,
                        rot_h,
                        &rot_mask,
                        opts.color,
                        opacity_scale,
                    );
                    x += step_x;
                }
                y += step_y;
                row += 1;
            }
        }
        WatermarkMode::BottomRight | WatermarkMode::BottomLeft | WatermarkMode::Center => {
            let margin = 20_i32;
            let out_w = out.width as i32;
            let out_h = out.height as i32;
            let (ox, oy) = match opts.mode {
                WatermarkMode::BottomRight => (
                    (out_w - mask_w - margin).max(4),
                    (out_h - mask_h - margin).max(4),
                ),
                WatermarkMode::BottomLeft => (
                    margin.min((out_w - mask_w).max(4)),
                    (out_h - mask_h - margin).max(4),
                ),
                WatermarkMode::Center => ((out_w - mask_w) / 2, (out_h - mask_h) / 2),
                WatermarkMode::DiagonalTile => unreachable!(),
            };
            let luma = 0.299 * opts.color.r as f32
                + 0.587 * opts.color.g as f32
                + 0.114 * opts.color.b as f32;
            let shadow_col = if luma > 140.0 {
                RgbaColor::new(15, 23, 42, 200)
            } else {
                RgbaColor::new(255, 255, 255, 200)
            };
            stamp_alpha_mask(
                &mut out,
                ox + 1,
                oy + 1,
                mask_w,
                mask_h,
                &mask,
                shadow_col,
                opacity_scale * 0.75,
            );
            stamp_alpha_mask(
                &mut out,
                ox,
                oy,
                mask_w,
                mask_h,
                &mask,
                opts.color,
                opacity_scale,
            );
        }
    }

    out
}

#[allow(clippy::too_many_arguments)]
fn stamp_alpha_mask(
    img: &mut CapturedImage,
    ox: i32,
    oy: i32,
    mask_w: i32,
    mask_h: i32,
    mask: &[u8],
    color: RgbaColor,
    opacity_scale: f32,
) {
    let w = img.width as i32;
    let h = img.height as i32;
    let x_start = (-ox).max(0);
    let y_start = (-oy).max(0);
    let x_end = (w - ox).min(mask_w);
    let y_end = (h - oy).min(mask_h);
    if x_start >= x_end || y_start >= y_end {
        return;
    }

    for my in y_start..y_end {
        let row_off = (my as usize) * (mask_w as usize);
        for mx in x_start..x_end {
            let m = mask[row_off + (mx as usize)];
            if m > 0 {
                let cov = (m as f32 / 255.0) * opacity_scale;
                blend_pixel_public(img, ox + mx, oy + my, color, cov);
            }
        }
    }
}

fn rotate_alpha_mask(mask: &[u8], w: i32, h: i32, angle_deg: f32) -> (i32, i32, Vec<u8>) {
    let rad = angle_deg.to_radians();
    let (sin_a, cos_a) = rad.sin_cos();
    let wf = w as f32;
    let hf = h as f32;
    let rot_w = ((wf * cos_a.abs() + hf * sin_a.abs()).ceil() as i32).max(1);
    let rot_h = ((wf * sin_a.abs() + hf * cos_a.abs()).ceil() as i32).max(1);
    let mut out = vec![0u8; (rot_w as usize) * (rot_h as usize)];

    let scx = wf * 0.5;
    let scy = hf * 0.5;
    let dcx = rot_w as f32 * 0.5;
    let dcy = rot_h as f32 * 0.5;

    for dy in 0..rot_h {
        let ry = (dy as f32 + 0.5) - dcy;
        for dx in 0..rot_w {
            let rx = (dx as f32 + 0.5) - dcx;
            // Inverse rotation (-angle) maps destination back into source mask.
            let sx = rx * cos_a + ry * sin_a + scx - 0.5;
            let sy = -rx * sin_a + ry * cos_a + scy - 0.5;
            if sx < -0.5 || sy < -0.5 || sx >= wf || sy >= hf {
                continue;
            }
            let x0 = (sx.floor() as i32).clamp(0, w - 1);
            let y0 = (sy.floor() as i32).clamp(0, h - 1);
            let x1 = (x0 + 1).min(w - 1);
            let y1 = (y0 + 1).min(h - 1);
            let fx = (sx - sx.floor()).clamp(0.0, 1.0);
            let fy = (sy - sy.floor()).clamp(0.0, 1.0);

            let v00 = mask[(y0 as usize) * (w as usize) + (x0 as usize)] as f32;
            let v10 = mask[(y0 as usize) * (w as usize) + (x1 as usize)] as f32;
            let v01 = mask[(y1 as usize) * (w as usize) + (x0 as usize)] as f32;
            let v11 = mask[(y1 as usize) * (w as usize) + (x1 as usize)] as f32;
            let top = v00 + (v10 - v00) * fx;
            let bot = v01 + (v11 - v01) * fx;
            let val = (top + (bot - top) * fy).round().clamp(0.0, 255.0) as u8;
            out[(dy as usize) * (rot_w as usize) + (dx as usize)] = val;
        }
    }

    (rot_w, rot_h, out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn expands_date_time_tokens_accurately() {
        let s = expand_watermark_tokens(
            "FlashPin · {date} @ {time} ({datetime})",
            2026,
            12,
            11,
            9,
            5,
        );
        assert_eq!(s, "FlashPin · 2026-12-11 @ 09:05 (2026-12-11 09:05)");
    }

    #[test]
    fn diagonal_tile_and_corner_watermarks_modify_expected_pixels() {
        let base = CapturedImage::new_filled(360, 240, [245, 245, 245, 255]).unwrap();

        let tile = apply_watermark(
            &base,
            &WatermarkOptions {
                enabled: true,
                text: "CONFIDENTIAL".to_string(),
                mode: WatermarkMode::DiagonalTile,
                opacity: 40,
                font_size: 22,
                color: RgbaColor::new(15, 23, 42, 255),
            },
        );
        let changed_tile = tile
            .bgra
            .as_chunks::<4>()
            .0
            .iter()
            .filter(|px| px[0] < 245 || px[1] < 245 || px[2] < 245)
            .count();
        assert!(
            changed_tile > 80,
            "expected tiled watermark pixels, got {changed_tile}"
        );

        let corner = apply_watermark(
            &base,
            &WatermarkOptions {
                enabled: true,
                text: "FlashPin".to_string(),
                mode: WatermarkMode::BottomRight,
                opacity: 60,
                font_size: 20,
                color: RgbaColor::new(15, 23, 42, 255),
            },
        );
        // Top-left quadrant must stay untouched in BottomRight mode.
        assert_eq!(&corner.bgra[0..4], &[245, 245, 245, 255]);
        let br_changed = (170..240)
            .flat_map(|y| (200..360).map(move |x| (y, x)))
            .filter(|&(y, x)| {
                let idx = (y * 360 + x) * 4;
                corner.bgra[idx] < 245
            })
            .count();
        assert!(
            br_changed > 20,
            "expected bottom-right watermark pixels, got {br_changed}"
        );
    }
}
