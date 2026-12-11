use capture::CapturedImage;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum BeautifyPreset {
    #[default]
    Aurora,
    Sunset,
    Mint,
    Slate,
    Snow,
}

impl BeautifyPreset {
    pub const ALL: [Self; 5] = [
        Self::Aurora,
        Self::Sunset,
        Self::Mint,
        Self::Slate,
        Self::Snow,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Aurora => "极光紫蓝",
            Self::Sunset => "日落珊瑚",
            Self::Mint => "青柠晴空",
            Self::Slate => "深邃石墨",
            Self::Snow => "素雅白雾",
        }
    }

    pub fn preview_rgb(self) -> [u8; 3] {
        match self {
            Self::Aurora => [102, 126, 234],
            Self::Sunset => [249, 115, 22],
            Self::Mint => [20, 184, 166],
            Self::Slate => [51, 65, 85],
            Self::Snow => [226, 232, 240],
        }
    }

    fn corners_rgb(self) -> ([f32; 3], [f32; 3], [f32; 3]) {
        match self {
            // top-left, middle, bottom-right
            Self::Aurora => (
                [99.0, 102.0, 241.0],
                [139.0, 92.0, 246.0],
                [56.0, 189.0, 248.0],
            ),
            Self::Sunset => (
                [244.0, 63.0, 94.0],
                [249.0, 115.0, 22.0],
                [250.0, 204.0, 21.0],
            ),
            Self::Mint => (
                [16.0, 185.0, 129.0],
                [20.0, 184.0, 166.0],
                [59.0, 130.0, 246.0],
            ),
            Self::Slate => ([30.0, 41.0, 59.0], [51.0, 65.0, 85.0], [15.0, 23.0, 42.0]),
            Self::Snow => (
                [241.0, 245.0, 249.0],
                [226.0, 232.0, 240.0],
                [219.0, 234.0, 254.0],
            ),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum WindowFrameStyle {
    #[default]
    MacOS,
    Win11,
    None,
}

impl WindowFrameStyle {
    pub fn label(self) -> &'static str {
        match self {
            Self::MacOS => "macOS 窗口",
            Self::Win11 => "Win11 窗口",
            Self::None => "无标题栏",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BeautifyOptions {
    pub enabled: bool,
    pub preset: BeautifyPreset,
    pub frame_style: WindowFrameStyle,
    pub padding: u32,
    pub corner_radius: u32,
    pub shadow_spread: u32,
}

impl Default for BeautifyOptions {
    fn default() -> Self {
        Self {
            enabled: false,
            preset: BeautifyPreset::Aurora,
            frame_style: WindowFrameStyle::MacOS,
            padding: 44,
            corner_radius: 14,
            shadow_spread: 24,
        }
    }
}

/// Composites `src` onto a clean studio mockup canvas with gradient backdrop, soft drop shadow,
/// anti-aliased rounded corners, and an optional macOS / Win11 window header bar.
pub fn beautify_image(src: &CapturedImage, opts: &BeautifyOptions) -> CapturedImage {
    if !opts.enabled || src.width == 0 || src.height == 0 {
        return src.clone();
    }

    let pad = opts.padding.clamp(12, 120);
    let titlebar_h: u32 = match opts.frame_style {
        WindowFrameStyle::None => 0,
        WindowFrameStyle::MacOS | WindowFrameStyle::Win11 => 28,
    };
    let card_w = src.width;
    let card_h = src.height + titlebar_h;
    let out_w = card_w + pad * 2;
    let out_h = card_h + pad * 2;

    let Ok(mut out) = CapturedImage::new_filled(out_w, out_h, [0, 0, 0, 255]) else {
        return src.clone();
    };

    let (c0, c1, c2) = opts.preset.corners_rgb();
    let inv_w = 1.0 / (out_w.saturating_sub(1).max(1)) as f32;
    let inv_h = 1.0 / (out_h.saturating_sub(1).max(1)) as f32;

    let card_left = pad as f32;
    let card_top = pad as f32;
    let card_half_w = card_w as f32 * 0.5;
    let card_half_h = card_h as f32 * 0.5;
    let card_cx = card_left + card_half_w;
    let card_cy = card_top + card_half_h;
    let radius = (opts.corner_radius as f32)
        .min(card_half_w)
        .min(card_half_h);
    let spread = opts.shadow_spread.max(4) as f32;
    let shadow_dy = 8.0_f32;

    let sb_x0 = (pad.saturating_sub(opts.shadow_spread + 4)) as usize;
    let sb_x1 = ((pad + card_w + opts.shadow_spread + 4).min(out_w)) as usize;
    let sb_y0 = (pad.saturating_sub(opts.shadow_spread + 4)) as usize;
    let sb_y1 = ((pad + card_h + opts.shadow_spread + 14).min(out_h)) as usize;

    let title_bg_rgb = match opts.preset {
        BeautifyPreset::Snow => [250.0_f32, 251.0, 253.0],
        _ => [248.0_f32, 250.0, 252.0],
    };

    for y in 0..out_h as usize {
        let fy = (y as f32) * inv_h;
        let in_shadow_y = y >= sb_y0 && y < sb_y1;
        for x in 0..out_w as usize {
            let fx = (x as f32) * inv_w;
            let t = (fx * 0.62 + fy * 0.38).clamp(0.0, 1.0);
            let (mut r, mut g, mut b) = if t < 0.5 {
                let u = t * 2.0;
                (
                    c0[0] + (c1[0] - c0[0]) * u,
                    c0[1] + (c1[1] - c0[1]) * u,
                    c0[2] + (c1[2] - c0[2]) * u,
                )
            } else {
                let u = (t - 0.5) * 2.0;
                (
                    c1[0] + (c2[0] - c1[0]) * u,
                    c1[1] + (c2[1] - c1[1]) * u,
                    c1[2] + (c2[2] - c1[2]) * u,
                )
            };

            if in_shadow_y && x >= sb_x0 && x < sb_x1 {
                let px = x as f32 + 0.5;
                let py = y as f32 + 0.5;

                // Soft drop shadow shifted slightly down.
                let sd_shadow = sd_rounded_box(
                    px - card_cx,
                    py - (card_cy + shadow_dy),
                    card_half_w,
                    card_half_h,
                    radius,
                );
                if sd_shadow < spread {
                    let s_cov = if sd_shadow <= 0.0 {
                        0.42
                    } else {
                        let norm = sd_shadow / spread;
                        0.42 * (-norm * norm * 3.4).exp()
                    };
                    let inv = 1.0 - s_cov;
                    r *= inv;
                    g *= inv;
                    b *= inv;
                }

                // Foreground card (titlebar + rounded screenshot).
                let sd_card =
                    sd_rounded_box(px - card_cx, py - card_cy, card_half_w, card_half_h, radius);
                if sd_card < 0.75 {
                    let cov = (0.75 - sd_card).clamp(0.0, 1.0);
                    let lx = (x as i32) - (pad as i32);
                    let ly = (y as i32) - (pad as i32);
                    let (mut fg_r, mut fg_g, mut fg_b) = if ly >= 0 && (ly as u32) < titlebar_h {
                        sample_titlebar(
                            opts.frame_style,
                            lx,
                            ly,
                            card_w as i32,
                            titlebar_h as i32,
                            title_bg_rgb,
                        )
                    } else {
                        let sy = (ly - titlebar_h as i32).clamp(0, src.height as i32 - 1) as usize;
                        let sx = lx.clamp(0, src.width as i32 - 1) as usize;
                        let si = (sy * src.width as usize + sx) * 4;
                        let sa = src.bgra[si + 3] as f32 / 255.0;
                        let sb = src.bgra[si] as f32;
                        let sg = src.bgra[si + 1] as f32;
                        let sr = src.bgra[si + 2] as f32;
                        (
                            title_bg_rgb[0] * (1.0 - sa) + sr * sa,
                            title_bg_rgb[1] * (1.0 - sa) + sg * sa,
                            title_bg_rgb[2] * (1.0 - sa) + sb * sa,
                        )
                    };

                    // Subtle 1px specular border around the card perimeter.
                    if sd_card > -1.1 {
                        fg_r = fg_r * 0.78 + 255.0 * 0.22;
                        fg_g = fg_g * 0.78 + 255.0 * 0.22;
                        fg_b = fg_b * 0.78 + 255.0 * 0.22;
                    }

                    r = r * (1.0 - cov) + fg_r * cov;
                    g = g * (1.0 - cov) + fg_g * cov;
                    b = b * (1.0 - cov) + fg_b * cov;
                }
            }

            let di = (y * out_w as usize + x) * 4;
            out.bgra[di] = b.clamp(0.0, 255.0) as u8;
            out.bgra[di + 1] = g.clamp(0.0, 255.0) as u8;
            out.bgra[di + 2] = r.clamp(0.0, 255.0) as u8;
            out.bgra[di + 3] = 255;
        }
    }

    out
}

#[inline]
fn sd_rounded_box(px: f32, py: f32, half_w: f32, half_h: f32, r: f32) -> f32 {
    let qx = px.abs() - (half_w - r);
    let qy = py.abs() - (half_h - r);
    let out_dist = (qx.max(0.0) * qx.max(0.0) + qy.max(0.0) * qy.max(0.0)).sqrt();
    let in_dist = qx.max(qy).min(0.0);
    out_dist + in_dist - r
}

#[inline]
fn sample_titlebar(
    style: WindowFrameStyle,
    lx: i32,
    ly: i32,
    card_w: i32,
    bar_h: i32,
    base_rgb: [f32; 3],
) -> (f32, f32, f32) {
    let mut r = base_rgb[0];
    let mut g = base_rgb[1];
    let mut b = base_rgb[2];

    if ly == bar_h - 1 {
        return (r - 18.0, g - 18.0, b - 18.0);
    }

    match style {
        WindowFrameStyle::None => {}
        WindowFrameStyle::MacOS => {
            let cy = bar_h as f32 * 0.5;
            let dots = [
                (18.0_f32, [255.0_f32, 95.0, 86.0]),
                (38.0_f32, [255.0_f32, 189.0, 46.0]),
                (58.0_f32, [39.0_f32, 201.0, 63.0]),
            ];
            let px = lx as f32 + 0.5;
            let py = ly as f32 + 0.5;
            for (cx, col) in dots {
                let d = ((px - cx).powi(2) + (py - cy).powi(2)).sqrt();
                if d < 6.4 {
                    let cov = (6.4 - d).clamp(0.0, 1.0);
                    r = r * (1.0 - cov) + col[0] * cov;
                    g = g * (1.0 - cov) + col[1] * cov;
                    b = b * (1.0 - cov) + col[2] * cov;
                }
            }
        }
        WindowFrameStyle::Win11 => {
            let cy = bar_h / 2;
            let right = card_w;
            // Minimize dash
            if (right - 74..right - 64).contains(&lx) && ly == cy {
                return (95.0, 105.0, 120.0);
            }
            // Maximize hollow square
            if (right - 50..=right - 41).contains(&lx)
                && (cy - 4..=cy + 4).contains(&ly)
                && (lx == right - 50 || lx == right - 41 || ly == cy - 4 || ly == cy + 4)
            {
                return (95.0, 105.0, 120.0);
            }
            // Close X
            let x_cx = right - 22;
            let dx = (lx - x_cx).abs();
            let dy = (ly - cy).abs();
            if dx <= 4 && dy <= 4 && (dx - dy).abs() <= 1 {
                return (100.0, 108.0, 122.0);
            }
        }
    }

    (r, g, b)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn beautify_adds_padding_titlebar_gradient_and_soft_shadow() {
        let img = CapturedImage::new_filled(120, 80, [40, 120, 210, 255]).unwrap();
        let opts = BeautifyOptions {
            enabled: true,
            preset: BeautifyPreset::Aurora,
            frame_style: WindowFrameStyle::MacOS,
            padding: 32,
            corner_radius: 12,
            shadow_spread: 18,
        };
        let out = beautify_image(&img, &opts);
        assert_eq!(out.width, 120 + 64);
        assert_eq!(out.height, 80 + 28 + 64);

        // Top-left backdrop pixel should be gradient-tinted, not flat black.
        assert!(out.bgra[0] > 100 && out.bgra[2] > 60);

        // Center pixel of screenshot area should preserve original color.
        let cx = (32 + 60) as usize;
        let cy = (32 + 28 + 40) as usize;
        let idx = (cy * out.width as usize + cx) * 4;
        assert_eq!(out.bgra[idx], 40);
        assert_eq!(out.bgra[idx + 1], 120);
        assert_eq!(out.bgra[idx + 2], 210);
    }
}
