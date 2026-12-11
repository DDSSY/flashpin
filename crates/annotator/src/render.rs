use std::ffi::c_void;

use capture::{CapturedImage, Rect};
use windows::core::w;
use windows::Win32::Foundation::{COLORREF, RECT};
use windows::Win32::Graphics::Gdi::{
    CreateCompatibleDC, CreateDIBSection, CreateFontW, DeleteDC, DeleteObject, DrawTextW,
    SelectObject, SetBkMode, SetTextColor, ANTIALIASED_QUALITY, BITMAPINFO, BITMAPINFOHEADER,
    BI_RGB, CLIP_DEFAULT_PRECIS, DEFAULT_CHARSET, DEFAULT_PITCH, DIB_RGB_COLORS, DT_CALCRECT,
    DT_NOPREFIX, DT_SINGLELINE, FF_SWISS, OUT_DEFAULT_PRECIS, TRANSPARENT,
};

use crate::{smooth_polyline, AnnotationItem, AnnotationShape, RgbaColor};

/// Bakes all `items` directly onto a cloned `CapturedImage` in crop-local BGRA pixel coordinates.
pub fn render_annotations(base: &CapturedImage, items: &[AnnotationItem]) -> CapturedImage {
    let mut out = base.clone();
    if items.is_empty() || out.width == 0 || out.height == 0 {
        return out;
    }

    for item in items {
        let shadow_color = RgbaColor::new(0, 0, 0, 110);
        match &item.shape {
            AnnotationShape::Mosaic { rect, block_size } => {
                apply_mosaic(&mut out, *rect, *block_size);
            }
            AnnotationShape::Blur { rect, radius } => {
                apply_blur(&mut out, *rect, *radius);
            }
            AnnotationShape::Spotlight { rect, dim_alpha } => {
                apply_spotlight(&mut out, *rect, *dim_alpha);
            }
            AnnotationShape::Rectangle { rect, filled } => {
                if item.shadow {
                    let sr = Rect::new(rect.x + 2, rect.y + 2, rect.width, rect.height);
                    draw_rectangle(
                        &mut out,
                        sr,
                        item.stroke_px,
                        shadow_color,
                        *filled,
                        item.dashed,
                    );
                }
                draw_rectangle(
                    &mut out,
                    *rect,
                    item.stroke_px,
                    item.color,
                    *filled,
                    item.dashed,
                );
            }
            AnnotationShape::Ellipse { rect, filled } => {
                if item.shadow {
                    let sr = Rect::new(rect.x + 2, rect.y + 2, rect.width, rect.height);
                    draw_ellipse(
                        &mut out,
                        sr,
                        item.stroke_px,
                        shadow_color,
                        *filled,
                        item.dashed,
                    );
                }
                draw_ellipse(
                    &mut out,
                    *rect,
                    item.stroke_px,
                    item.color,
                    *filled,
                    item.dashed,
                );
            }
            AnnotationShape::Arrow { start, end } => {
                if item.shadow {
                    draw_arrow(
                        &mut out,
                        (start.0 + 2.0, start.1 + 2.0),
                        (end.0 + 2.0, end.1 + 2.0),
                        item.stroke_px,
                        shadow_color,
                        item.dashed,
                    );
                }
                draw_arrow(
                    &mut out,
                    *start,
                    *end,
                    item.stroke_px,
                    item.color,
                    item.dashed,
                );
            }
            AnnotationShape::Freehand { points } => {
                let smoothed = smooth_polyline(points, 2);
                if item.shadow {
                    let sp: Vec<(f32, f32)> =
                        smoothed.iter().map(|&(x, y)| (x + 2.0, y + 2.0)).collect();
                    draw_freehand(&mut out, &sp, item.stroke_px, shadow_color, item.dashed);
                }
                draw_freehand(&mut out, &smoothed, item.stroke_px, item.color, item.dashed);
            }
            AnnotationShape::Highlighter { points } => {
                let smoothed = smooth_polyline(points, 2);
                draw_highlighter(&mut out, &smoothed, item.stroke_px, item.color);
            }
            AnnotationShape::Text {
                pos,
                content,
                font_size,
            } => {
                if item.shadow {
                    draw_gdi_text(
                        &mut out,
                        (pos.0 + 2.0, pos.1 + 2.0),
                        content,
                        *font_size,
                        shadow_color,
                    );
                }
                draw_gdi_text(&mut out, *pos, content, *font_size, item.color);
            }
            AnnotationShape::StepNumber {
                center,
                number,
                radius,
            } => {
                if item.shadow {
                    draw_step_number(
                        &mut out,
                        (center.0 + 2.0, center.1 + 2.0),
                        *number,
                        *radius,
                        shadow_color,
                    );
                }
                draw_step_number(&mut out, *center, *number, *radius, item.color);
            }
            AnnotationShape::Loupe {
                source,
                target,
                radius,
                zoom,
            } => {
                apply_loupe(
                    &mut out,
                    *source,
                    *target,
                    *radius,
                    *zoom,
                    item.stroke_px,
                    item.color,
                );
            }
        }
    }

    out
}

/// Dims everything outside `rect` using `dim_alpha` and frames the highlighted focus zone.
fn apply_spotlight(img: &mut CapturedImage, rect: Rect, dim_alpha: u8) {
    let bounds = Rect::new(0, 0, img.width as i32, img.height as i32);
    let focus = rect.intersect(bounds);
    let dim_color = RgbaColor::new(0, 0, 0, dim_alpha.max(40));
    let w = img.width as i32;
    let h = img.height as i32;

    match focus {
        Some(f) => {
            for y in 0..h {
                for x in 0..w {
                    if x < f.x || x >= f.right() || y < f.y || y >= f.bottom() {
                        blend_pixel(img, x, y, dim_color, 1.0);
                    }
                }
            }
            draw_rectangle(
                img,
                f,
                1.5,
                RgbaColor::new(255, 255, 255, 196),
                false,
                false,
            );
        }
        None => {
            for y in 0..h {
                for x in 0..w {
                    blend_pixel(img, x, y, dim_color, 1.0);
                }
            }
        }
    }
}

/// Applies smooth anti-aliased rounded corners (alpha mask) for clean modern card exports.
pub fn apply_rounded_corners(img: &CapturedImage, radius_px: u32) -> CapturedImage {
    let mut out = img.clone();
    if radius_px == 0 || out.width < 2 || out.height < 2 {
        return out;
    }
    let w = out.width as i32;
    let h = out.height as i32;
    let r = (radius_px as f32).min((w.min(h) as f32) * 0.5);
    let ri = r.ceil() as i32;

    let corners = [
        (0..ri, 0..ri, r, r),
        ((w - ri).max(0)..w, 0..ri, w as f32 - r, r),
        (0..ri, (h - ri).max(0)..h, r, h as f32 - r),
        (
            (w - ri).max(0)..w,
            (h - ri).max(0)..h,
            w as f32 - r,
            h as f32 - r,
        ),
    ];

    for (x_range, y_range, cx, cy) in corners {
        for y in y_range {
            let py = y as f32 + 0.5;
            let in_top_or_bot = if cy <= r + 0.5 { py < cy } else { py > cy };
            if !in_top_or_bot {
                continue;
            }
            for x in x_range.clone() {
                let px = x as f32 + 0.5;
                let in_left_or_right = if cx <= r + 0.5 { px < cx } else { px > cx };
                if !in_left_or_right {
                    continue;
                }
                let dist = ((px - cx).powi(2) + (py - cy).powi(2)).sqrt();
                if dist > r - 0.5 {
                    let cov = (r + 0.5 - dist).clamp(0.0, 1.0);
                    let idx = ((y as usize) * (out.width as usize) + (x as usize)) * 4;
                    if idx + 4 <= out.bgra.len() {
                        let new_a = ((out.bgra[idx + 3] as f32) * cov).round() as u8;
                        out.bgra[idx + 3] = new_a;
                        if new_a == 0 {
                            out.bgra[idx] = 0;
                            out.bgra[idx + 1] = 0;
                            out.bgra[idx + 2] = 0;
                        }
                    }
                }
            }
        }
    }
    out
}

/// Renders only background pixel effects (`Mosaic` and `Blur`) onto a cloned crop
/// so the interactive snip overlay can display live WYSIWYG previews under vector shapes.
pub fn render_pixel_effects_only(base: &CapturedImage, items: &[AnnotationItem]) -> CapturedImage {
    let mut out = base.clone();
    if items.is_empty() || out.width == 0 || out.height == 0 {
        return out;
    }
    for item in items {
        match &item.shape {
            AnnotationShape::Mosaic { rect, block_size } => {
                apply_mosaic(&mut out, *rect, *block_size);
            }
            AnnotationShape::Blur { rect, radius } => {
                apply_blur(&mut out, *rect, *radius);
            }
            AnnotationShape::Spotlight { rect, dim_alpha } => {
                apply_spotlight(&mut out, *rect, *dim_alpha);
            }
            AnnotationShape::Loupe {
                source,
                target,
                radius,
                zoom,
            } => {
                apply_loupe(
                    &mut out,
                    *source,
                    *target,
                    *radius,
                    *zoom,
                    item.stroke_px,
                    item.color,
                );
            }
            _ => {}
        }
    }
    out
}

pub(crate) fn blend_pixel_public(
    img: &mut CapturedImage,
    x: i32,
    y: i32,
    color: RgbaColor,
    coverage: f32,
) {
    blend_pixel(img, x, y, color, coverage);
}

#[allow(clippy::too_many_arguments)]
fn apply_loupe(
    img: &mut CapturedImage,
    source: (f32, f32),
    target: (f32, f32),
    radius: f32,
    zoom: f32,
    stroke_px: f32,
    color: RgbaColor,
) {
    if img.width == 0 || img.height == 0 {
        return;
    }
    let snapshot = img.clone();
    let r = radius.clamp(32.0, 180.0);
    let z = zoom.clamp(1.5, 5.0);
    let ring_w = stroke_px.clamp(2.0, 4.5);
    let src_r = (r / z).clamp(10.0, r * 0.7);

    let dx_st = target.0 - source.0;
    let dy_st = target.1 - source.1;
    let dist_st = (dx_st * dx_st + dy_st * dy_st).sqrt();

    if dist_st > r * 0.45 {
        // Draw source focus ring and crisp connector before lens bubble.
        draw_circle_stroke(img, source, src_r, 2.0, color);
        if dist_st > src_r + r + 2.0 {
            let ux = dx_st / dist_st;
            let uy = dy_st / dist_st;
            let p0 = (source.0 + ux * (src_r + 1.0), source.1 + uy * (src_r + 1.0));
            let p1 = (target.0 - ux * r, target.1 - uy * r);
            draw_capsule_segment(img, p0, p1, 1.1, color);
        }
    }

    // Soft circular drop shadow under lens
    let shadow_spread = 14.0_f32;
    let shadow_cy = target.1 + 4.0;
    let s_pad = (r + shadow_spread + 2.0).ceil() as i32;
    let s_min_x = (target.0.floor() as i32 - s_pad).max(0);
    let s_max_x = (target.0.ceil() as i32 + s_pad + 1).min(img.width as i32);
    let s_min_y = (shadow_cy.floor() as i32 - s_pad).max(0);
    let s_max_y = (shadow_cy.ceil() as i32 + s_pad + 1).min(img.height as i32);
    for y in s_min_y..s_max_y {
        let py = y as f32 + 0.5;
        for x in s_min_x..s_max_x {
            let px = x as f32 + 0.5;
            let d = ((px - target.0).powi(2) + (py - shadow_cy).powi(2)).sqrt() - r;
            if d > -1.0 && d < shadow_spread {
                let norm = d.max(0.0) / shadow_spread;
                let a = (0.30 * (-norm * norm * 3.4).exp()).clamp(0.0, 0.30);
                blend_pixel(img, x, y, RgbaColor::new(0, 0, 0, 255), a);
            }
        }
    }

    // Bilinear magnified interior inside lens circle
    let w = img.width as i32;
    let h = img.height as i32;
    let max_sx = (snapshot.width - 1) as f32;
    let max_sy = (snapshot.height - 1) as f32;
    let l_pad = (r + ring_w + 2.0).ceil() as i32;
    let min_x = (target.0.floor() as i32 - l_pad).max(0);
    let max_x = (target.0.ceil() as i32 + l_pad + 1).min(w);
    let min_y = (target.1.floor() as i32 - l_pad).max(0);
    let max_y = (target.1.ceil() as i32 + l_pad + 1).min(h);

    for y in min_y..max_y {
        let py = y as f32 + 0.5;
        let dy = py - target.1;
        for x in min_x..max_x {
            let px = x as f32 + 0.5;
            let dx = px - target.0;
            let dist = (dx * dx + dy * dy).sqrt();
            if dist <= r + 0.75 {
                let cov = (r + 0.75 - dist).clamp(0.0, 1.0);
                let sx = (source.0 + dx / z).clamp(0.0, max_sx);
                let sy = (source.1 + dy / z).clamp(0.0, max_sy);
                let [b, g, red, _a] = sample_bilinear_bgra(&snapshot, sx, sy);
                blend_pixel(img, x, y, RgbaColor::new(red, g, b, 255), cov);
            }
        }
    }

    // Subtle bright inner rim + outer colored bezel ring
    draw_circle_stroke(
        img,
        target,
        (r - ring_w * 0.5 - 1.0).max(4.0),
        1.0,
        RgbaColor::new(255, 255, 255, 165),
    );
    draw_circle_stroke(img, target, r, ring_w, color);
}

#[inline]
fn sample_bilinear_bgra(img: &CapturedImage, sx: f32, sy: f32) -> [u8; 4] {
    let w = img.width as usize;
    let h = img.height as usize;
    let x0 = (sx.floor() as usize).min(w - 1);
    let y0 = (sy.floor() as usize).min(h - 1);
    let x1 = (x0 + 1).min(w - 1);
    let y1 = (y0 + 1).min(h - 1);
    let fx = (sx - sx.floor()).clamp(0.0, 1.0);
    let fy = (sy - sy.floor()).clamp(0.0, 1.0);

    let i00 = (y0 * w + x0) * 4;
    let i10 = (y0 * w + x1) * 4;
    let i01 = (y1 * w + x0) * 4;
    let i11 = (y1 * w + x1) * 4;

    let mut out = [255u8; 4];
    for (c, ch_out) in out.iter_mut().enumerate().take(3) {
        let v00 = img.bgra[i00 + c] as f32;
        let v10 = img.bgra[i10 + c] as f32;
        let v01 = img.bgra[i01 + c] as f32;
        let v11 = img.bgra[i11 + c] as f32;
        let top = v00 + (v10 - v00) * fx;
        let bot = v01 + (v11 - v01) * fx;
        *ch_out = (top + (bot - top) * fy).round().clamp(0.0, 255.0) as u8;
    }
    out
}

fn draw_circle_stroke(
    img: &mut CapturedImage,
    center: (f32, f32),
    radius: f32,
    stroke_px: f32,
    color: RgbaColor,
) {
    let half = (stroke_px * 0.5).max(0.5);
    let pad = (radius + half + 1.5).ceil() as i32;
    let min_x = (center.0.floor() as i32 - pad).max(0);
    let max_x = (center.0.ceil() as i32 + pad + 1).min(img.width as i32);
    let min_y = (center.1.floor() as i32 - pad).max(0);
    let max_y = (center.1.ceil() as i32 + pad + 1).min(img.height as i32);

    for y in min_y..max_y {
        let dy = (y as f32 + 0.5) - center.1;
        for x in min_x..max_x {
            let dx = (x as f32 + 0.5) - center.0;
            let d = ((dx * dx + dy * dy).sqrt() - radius).abs();
            if d <= half + 0.75 {
                let cov = (half + 0.75 - d).clamp(0.0, 1.0);
                blend_pixel(img, x, y, color, cov);
            }
        }
    }
}

#[inline]
fn blend_pixel(img: &mut CapturedImage, x: i32, y: i32, color: RgbaColor, coverage: f32) {
    if x < 0 || y < 0 || x >= img.width as i32 || y >= img.height as i32 {
        return;
    }
    let alpha = ((color.a as f32 / 255.0) * coverage).clamp(0.0, 1.0);
    if alpha <= 0.0 {
        return;
    }
    let idx = ((y as usize) * (img.width as usize) + (x as usize)) * 4;
    if idx + 4 > img.bgra.len() {
        return;
    }
    if alpha >= 0.999 {
        img.bgra[idx] = color.b;
        img.bgra[idx + 1] = color.g;
        img.bgra[idx + 2] = color.r;
        img.bgra[idx + 3] = 255;
        return;
    }
    let inv = 1.0 - alpha;
    img.bgra[idx] = (color.b as f32 * alpha + img.bgra[idx] as f32 * inv).round() as u8;
    img.bgra[idx + 1] = (color.g as f32 * alpha + img.bgra[idx + 1] as f32 * inv).round() as u8;
    img.bgra[idx + 2] = (color.r as f32 * alpha + img.bgra[idx + 2] as f32 * inv).round() as u8;
    img.bgra[idx + 3] = 255;
}

fn apply_mosaic(img: &mut CapturedImage, rect: Rect, block_size: u32) {
    let bounds = Rect::new(0, 0, img.width as i32, img.height as i32);
    let Some(clamped) = rect.intersect(bounds) else {
        return;
    };
    let step = block_size.max(4) as i32;
    let x_end = clamped.right();
    let y_end = clamped.bottom();
    let stride = img.width as usize;

    let mut by = clamped.y;
    while by < y_end {
        let bh_end = (by + step).min(y_end);
        let mut bx = clamped.x;
        while bx < x_end {
            let bw_end = (bx + step).min(x_end);
            let mut sum_b = 0u64;
            let mut sum_g = 0u64;
            let mut sum_r = 0u64;
            let mut count = 0u64;

            for y in by..bh_end {
                let row = (y as usize) * stride;
                for x in bx..bw_end {
                    let idx = (row + x as usize) * 4;
                    sum_b += img.bgra[idx] as u64;
                    sum_g += img.bgra[idx + 1] as u64;
                    sum_r += img.bgra[idx + 2] as u64;
                    count += 1;
                }
            }

            if let (Some(b), Some(g), Some(r)) = (
                sum_b.checked_div(count),
                sum_g.checked_div(count),
                sum_r.checked_div(count),
            ) {
                let avg_b = b as u8;
                let avg_g = g as u8;
                let avg_r = r as u8;
                for y in by..bh_end {
                    let row = (y as usize) * stride;
                    for x in bx..bw_end {
                        let idx = (row + x as usize) * 4;
                        img.bgra[idx] = avg_b;
                        img.bgra[idx + 1] = avg_g;
                        img.bgra[idx + 2] = avg_r;
                        img.bgra[idx + 3] = 255;
                    }
                }
            }
            bx += step;
        }
        by += step;
    }
}

/// 2-pass separable box blur approximating a Gaussian blur inside `rect`.
fn apply_blur(img: &mut CapturedImage, rect: Rect, radius: u32) {
    let bounds = Rect::new(0, 0, img.width as i32, img.height as i32);
    let Some(clamped) = rect.intersect(bounds) else {
        return;
    };
    let r = radius.clamp(1, 32) as i32;
    let rw = clamped.width as usize;
    let rh = clamped.height as usize;
    if rw < 2 || rh < 2 {
        return;
    }

    let stride = img.width as usize;
    let mut work = vec![0u8; rw * rh * 4];
    for row in 0..rh {
        let src_start = (((clamped.y as usize) + row) * stride + clamped.x as usize) * 4;
        let dst_start = row * rw * 4;
        work[dst_start..dst_start + rw * 4]
            .copy_from_slice(&img.bgra[src_start..src_start + rw * 4]);
    }
    let mut temp = vec![0u8; rw * rh * 4];

    for _ in 0..2 {
        // Horizontal pass: work -> temp
        for row in 0..rh {
            let row_off = row * rw * 4;
            for x in 0..rw {
                let x0 = (x as i32 - r).max(0) as usize;
                let x1 = (x as i32 + r).min(rw as i32 - 1) as usize;
                let count = (x1 - x0 + 1) as u32;
                let mut sb = 0u32;
                let mut sg = 0u32;
                let mut sr = 0u32;
                for kx in x0..=x1 {
                    let i = row_off + kx * 4;
                    sb += work[i] as u32;
                    sg += work[i + 1] as u32;
                    sr += work[i + 2] as u32;
                }
                let o = row_off + x * 4;
                temp[o] = (sb / count) as u8;
                temp[o + 1] = (sg / count) as u8;
                temp[o + 2] = (sr / count) as u8;
                temp[o + 3] = 255;
            }
        }

        // Vertical pass: temp -> work
        for x in 0..rw {
            for y in 0..rh {
                let y0 = (y as i32 - r).max(0) as usize;
                let y1 = (y as i32 + r).min(rh as i32 - 1) as usize;
                let count = (y1 - y0 + 1) as u32;
                let mut sb = 0u32;
                let mut sg = 0u32;
                let mut sr = 0u32;
                for ky in y0..=y1 {
                    let i = (ky * rw + x) * 4;
                    sb += temp[i] as u32;
                    sg += temp[i + 1] as u32;
                    sr += temp[i + 2] as u32;
                }
                let o = (y * rw + x) * 4;
                work[o] = (sb / count) as u8;
                work[o + 1] = (sg / count) as u8;
                work[o + 2] = (sr / count) as u8;
                work[o + 3] = 255;
            }
        }
    }

    for row in 0..rh {
        let src_start = row * rw * 4;
        let dst_start = (((clamped.y as usize) + row) * stride + clamped.x as usize) * 4;
        img.bgra[dst_start..dst_start + rw * 4]
            .copy_from_slice(&work[src_start..src_start + rw * 4]);
    }
}

fn draw_rectangle(
    img: &mut CapturedImage,
    rect: Rect,
    stroke_px: f32,
    color: RgbaColor,
    filled: bool,
    dashed: bool,
) {
    if rect.width <= 0 || rect.height <= 0 {
        return;
    }
    if filled || !dashed {
        let thickness = stroke_px.round().max(1.0) as i32;
        let l = rect.x;
        let t = rect.y;
        let r = rect.right();
        let b = rect.bottom();

        let min_x = l.max(0);
        let max_x = r.min(img.width as i32);
        let min_y = t.max(0);
        let max_y = b.min(img.height as i32);

        for y in min_y..max_y {
            let on_tb = (y - t) < thickness || (b - 1 - y) < thickness;
            for x in min_x..max_x {
                if filled || on_tb || (x - l) < thickness || (r - 1 - x) < thickness {
                    blend_pixel(img, x, y, color, 1.0);
                }
            }
        }
        return;
    }

    let l = rect.x as f32 + 0.5;
    let t = rect.y as f32 + 0.5;
    let r = (rect.right() - 1).max(rect.x) as f32 + 0.5;
    let b = (rect.bottom() - 1).max(rect.y) as f32 + 0.5;
    let radius = (stroke_px.max(1.0)) * 0.5;
    let dash = (stroke_px * 3.0).max(8.0);
    let gap = (stroke_px * 2.0).max(5.0);
    let mut phase = 0.0_f32;
    for (p0, p1) in [
        ((l, t), (r, t)),
        ((r, t), (r, b)),
        ((r, b), (l, b)),
        ((l, b), (l, t)),
    ] {
        phase = draw_dashed_capsule_segment(img, p0, p1, radius, color, dash, gap, phase);
    }
}

fn draw_ellipse(
    img: &mut CapturedImage,
    rect: Rect,
    stroke_px: f32,
    color: RgbaColor,
    filled: bool,
    dashed: bool,
) {
    if rect.width < 2 || rect.height < 2 {
        return;
    }
    let rx = (rect.width as f32) * 0.5;
    let ry = (rect.height as f32) * 0.5;
    let cx = rect.x as f32 + rx;
    let cy = rect.y as f32 + ry;
    if filled || !dashed {
        let half_stroke = stroke_px.max(1.0) * 0.5;

        let pad = (half_stroke + 2.0).ceil() as i32;
        let min_x = (rect.x - pad).max(0);
        let min_y = (rect.y - pad).max(0);
        let max_x = (rect.right() + pad).min(img.width as i32);
        let max_y = (rect.bottom() + pad).min(img.height as i32);

        for y in min_y..max_y {
            let dy = (y as f32 + 0.5) - cy;
            for x in min_x..max_x {
                let dx = (x as f32 + 0.5) - cx;
                let nx = dx / rx;
                let ny = dy / ry;
                let norm = (nx * nx + ny * ny).sqrt();
                if filled && norm <= 1.0 {
                    blend_pixel(img, x, y, color, 1.0);
                    continue;
                }
                if norm < 1e-6 {
                    continue;
                }
                let grad_x = nx / rx;
                let grad_y = ny / ry;
                let grad_len = (grad_x * grad_x + grad_y * grad_y).sqrt().max(1e-6);
                let approx_dist = (norm - 1.0).abs() / grad_len;
                if approx_dist <= half_stroke + 0.75 {
                    let coverage = (half_stroke + 0.75 - approx_dist).clamp(0.0, 1.0);
                    blend_pixel(img, x, y, color, coverage);
                }
            }
        }
        return;
    }

    let steps = (((rx + ry) * std::f32::consts::PI) / 4.0)
        .round()
        .clamp(28.0, 180.0) as usize;
    let radius = stroke_px.max(1.0) * 0.5;
    let dash = (stroke_px * 3.0).max(8.0);
    let gap = (stroke_px * 2.0).max(5.0);
    let mut phase = 0.0_f32;
    let mut prev = (cx + rx, cy);
    for i in 1..=steps {
        let ang = (i as f32 / steps as f32) * std::f32::consts::TAU;
        let cur = (cx + rx * ang.cos(), cy + ry * ang.sin());
        phase = draw_dashed_capsule_segment(img, prev, cur, radius, color, dash, gap, phase);
        prev = cur;
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_dashed_capsule_segment(
    img: &mut CapturedImage,
    a: (f32, f32),
    b: (f32, f32),
    radius: f32,
    color: RgbaColor,
    dash_len: f32,
    gap_len: f32,
    phase_in: f32,
) -> f32 {
    let dx = b.0 - a.0;
    let dy = b.1 - a.1;
    let total = (dx * dx + dy * dy).sqrt();
    if total < 1e-4 {
        if phase_in < dash_len {
            draw_capsule_segment(img, a, b, radius, color);
        }
        return phase_in;
    }
    let period = (dash_len + gap_len).max(1.0);
    let mut pos = 0.0_f32;
    let mut phase = phase_in % period;
    while pos < total {
        if phase < dash_len {
            let rem_dash = dash_len - phase;
            let seg_end = (pos + rem_dash).min(total);
            let t0 = pos / total;
            let t1 = seg_end / total;
            draw_capsule_segment(
                img,
                (a.0 + dx * t0, a.1 + dy * t0),
                (a.0 + dx * t1, a.1 + dy * t1),
                radius,
                color,
            );
            let step = seg_end - pos;
            pos = seg_end;
            phase = (phase + step) % period;
        } else {
            let rem_gap = period - phase;
            let seg_end = (pos + rem_gap).min(total);
            let step = seg_end - pos;
            pos = seg_end;
            phase = (phase + step) % period;
        }
    }
    phase
}

fn draw_capsule_segment(
    img: &mut CapturedImage,
    a: (f32, f32),
    b: (f32, f32),
    radius: f32,
    color: RgbaColor,
) {
    let r = radius.max(0.5);
    let pad = (r + 1.5).ceil() as i32;
    let min_x = (a.0.min(b.0).floor() as i32 - pad).max(0);
    let min_y = (a.1.min(b.1).floor() as i32 - pad).max(0);
    let max_x = (a.0.max(b.0).ceil() as i32 + pad + 1).min(img.width as i32);
    let max_y = (a.1.max(b.1).ceil() as i32 + pad + 1).min(img.height as i32);

    let abx = b.0 - a.0;
    let aby = b.1 - a.1;
    let ab_len2 = abx * abx + aby * aby;

    for y in min_y..max_y {
        let py = y as f32 + 0.5;
        for x in min_x..max_x {
            let px = x as f32 + 0.5;
            let t = if ab_len2 > 1e-6 {
                (((px - a.0) * abx + (py - a.1) * aby) / ab_len2).clamp(0.0, 1.0)
            } else {
                0.0
            };
            let cx = a.0 + abx * t;
            let cy = a.1 + aby * t;
            let dist = ((px - cx).powi(2) + (py - cy).powi(2)).sqrt();
            if dist <= r + 0.75 {
                let coverage = (r + 0.75 - dist).clamp(0.0, 1.0);
                blend_pixel(img, x, y, color, coverage);
            }
        }
    }
}

fn draw_arrow(
    img: &mut CapturedImage,
    start: (f32, f32),
    end: (f32, f32),
    stroke_px: f32,
    color: RgbaColor,
    dashed: bool,
) {
    let dx = end.0 - start.0;
    let dy = end.1 - start.1;
    let len = (dx * dx + dy * dy).sqrt();
    if len < 1.0 {
        return;
    }
    let ux = dx / len;
    let uy = dy / len;
    let px = -uy;
    let py = ux;

    let head_len = (stroke_px * 4.5).max(14.0).min(len * 0.65);
    let head_half_w = (stroke_px * 2.4).max(7.5);
    let shaft_end = (
        end.0 - ux * (head_len * 0.65),
        end.1 - uy * (head_len * 0.65),
    );

    if dashed {
        let dash = (stroke_px * 3.0).max(8.0);
        let gap = (stroke_px * 2.0).max(5.0);
        let _ = draw_dashed_capsule_segment(
            img,
            start,
            shaft_end,
            stroke_px * 0.5,
            color,
            dash,
            gap,
            0.0,
        );
    } else {
        draw_capsule_segment(img, start, shaft_end, stroke_px * 0.5, color);
    }

    let base_center = (end.0 - ux * head_len, end.1 - uy * head_len);
    let v0 = end;
    let v1 = (
        base_center.0 + px * head_half_w,
        base_center.1 + py * head_half_w,
    );
    let v2 = (
        base_center.0 - px * head_half_w,
        base_center.1 - py * head_half_w,
    );
    fill_triangle(img, v0, v1, v2, color);
}

fn fill_triangle(
    img: &mut CapturedImage,
    v0: (f32, f32),
    v1: (f32, f32),
    v2: (f32, f32),
    color: RgbaColor,
) {
    let min_x = (v0.0.min(v1.0).min(v2.0).floor() as i32 - 1).max(0);
    let min_y = (v0.1.min(v1.1).min(v2.1).floor() as i32 - 1).max(0);
    let max_x = (v0.0.max(v1.0).max(v2.0).ceil() as i32 + 2).min(img.width as i32);
    let max_y = (v0.1.max(v1.1).max(v2.1).ceil() as i32 + 2).min(img.height as i32);

    let area = edge_fn(v0, v1, v2);
    if area.abs() < 1e-4 {
        return;
    }
    let sign = if area >= 0.0 { 1.0 } else { -1.0 };

    for y in min_y..max_y {
        let p_y = y as f32 + 0.5;
        for x in min_x..max_x {
            let p = (x as f32 + 0.5, p_y);
            let w0 = edge_fn(v1, v2, p) * sign;
            let w1 = edge_fn(v2, v0, p) * sign;
            let w2 = edge_fn(v0, v1, p) * sign;
            if w0 >= 0.0 && w1 >= 0.0 && w2 >= 0.0 {
                blend_pixel(img, x, y, color, 1.0);
            }
        }
    }
}

#[inline]
fn edge_fn(a: (f32, f32), b: (f32, f32), c: (f32, f32)) -> f32 {
    (b.0 - a.0) * (c.1 - a.1) - (b.1 - a.1) * (c.0 - a.0)
}

fn draw_freehand(
    img: &mut CapturedImage,
    points: &[(f32, f32)],
    stroke_px: f32,
    color: RgbaColor,
    dashed: bool,
) {
    if points.is_empty() {
        return;
    }
    let radius = stroke_px.max(1.0) * 0.5;
    if points.len() == 1 {
        draw_capsule_segment(img, points[0], points[0], radius, color);
        return;
    }
    if dashed {
        let dash = (stroke_px * 3.0).max(8.0);
        let gap = (stroke_px * 2.0).max(5.0);
        let mut phase = 0.0_f32;
        for pair in points.windows(2) {
            phase =
                draw_dashed_capsule_segment(img, pair[0], pair[1], radius, color, dash, gap, phase);
        }
    } else {
        for pair in points.windows(2) {
            draw_capsule_segment(img, pair[0], pair[1], radius, color);
        }
    }
}

/// Renders a highlighter stroke with single-pass coverage blending so overlapping joints
/// keep uniform translucency without ugly dark bands.
fn draw_highlighter(
    img: &mut CapturedImage,
    points: &[(f32, f32)],
    stroke_px: f32,
    color: RgbaColor,
) {
    if points.is_empty() {
        return;
    }
    let radius = (stroke_px * 2.4).max(7.0);
    let pad = (radius + 2.0).ceil() as i32;

    let mut min_x = f32::INFINITY;
    let mut min_y = f32::INFINITY;
    let mut max_x = f32::NEG_INFINITY;
    let mut max_y = f32::NEG_INFINITY;
    for &(x, y) in points {
        min_x = min_x.min(x);
        min_y = min_y.min(y);
        max_x = max_x.max(x);
        max_y = max_y.max(y);
    }

    let x0 = (min_x.floor() as i32 - pad).max(0);
    let y0 = (min_y.floor() as i32 - pad).max(0);
    let x1 = (max_x.ceil() as i32 + pad + 1).min(img.width as i32);
    let y1 = (max_y.ceil() as i32 + pad + 1).min(img.height as i32);
    if x1 <= x0 || y1 <= y0 {
        return;
    }

    let w = (x1 - x0) as usize;
    let h = (y1 - y0) as usize;
    let mut mask = vec![0.0_f32; w * h];

    let stamp_segment = |mask: &mut [f32], a: (f32, f32), b: (f32, f32)| {
        let sx0 = ((a.0.min(b.0).floor() as i32 - pad).max(x0) - x0) as usize;
        let sy0 = ((a.1.min(b.1).floor() as i32 - pad).max(y0) - y0) as usize;
        let sx1 = ((a.0.max(b.0).ceil() as i32 + pad + 1).min(x1) - x0) as usize;
        let sy1 = ((a.1.max(b.1).ceil() as i32 + pad + 1).min(y1) - y0) as usize;

        let abx = b.0 - a.0;
        let aby = b.1 - a.1;
        let ab_len2 = abx * abx + aby * aby;

        for my in sy0..sy1 {
            let py = (y0 + my as i32) as f32 + 0.5;
            for mx in sx0..sx1 {
                let px = (x0 + mx as i32) as f32 + 0.5;
                let t = if ab_len2 > 1e-6 {
                    (((px - a.0) * abx + (py - a.1) * aby) / ab_len2).clamp(0.0, 1.0)
                } else {
                    0.0
                };
                let cx = a.0 + abx * t;
                let cy = a.1 + aby * t;
                let dist = ((px - cx).powi(2) + (py - cy).powi(2)).sqrt();
                if dist <= radius + 0.75 {
                    let cov = (radius + 0.75 - dist).clamp(0.0, 1.0);
                    let cell = &mut mask[my * w + mx];
                    *cell = cell.max(cov);
                }
            }
        }
    };

    if points.len() == 1 {
        stamp_segment(&mut mask, points[0], points[0]);
    } else {
        for pair in points.windows(2) {
            stamp_segment(&mut mask, pair[0], pair[1]);
        }
    }

    let hl_color = RgbaColor::new(color.r, color.g, color.b, 98);
    for my in 0..h {
        let y = y0 + my as i32;
        for mx in 0..w {
            let cov = mask[my * w + mx];
            if cov > 0.0 {
                blend_pixel(img, x0 + mx as i32, y, hl_color, cov);
            }
        }
    }
}

/// Renders Chinese/Latin text onto an alpha mask (`0..=255` per pixel) via Win32 GDI.
pub(crate) fn rasterize_gdi_text_mask(
    content: &str,
    height_px: i32,
    weight: i32,
) -> Option<(i32, i32, Vec<u8>)> {
    let trimmed = content.trim_end_matches(['\r', '\n']);
    if trimmed.is_empty() {
        return None;
    }

    let mut wide: Vec<u16> = trimmed.encode_utf16().collect();
    if wide.is_empty() {
        return None;
    }

    let height_px = height_px.clamp(12, 96);
    unsafe {
        let dc = CreateCompatibleDC(None);
        if dc.is_invalid() {
            return None;
        }

        let text_face = if std::path::Path::new(r"C:\Windows\Fonts\NotoSansSC-VF.ttf").exists() {
            w!("Noto Sans SC")
        } else {
            w!("Microsoft YaHei UI")
        };
        let font = CreateFontW(
            -height_px,
            0,
            0,
            0,
            weight,
            0,
            0,
            0,
            DEFAULT_CHARSET,
            OUT_DEFAULT_PRECIS,
            CLIP_DEFAULT_PRECIS,
            ANTIALIASED_QUALITY,
            DEFAULT_PITCH.0 as u32 | FF_SWISS.0 as u32,
            text_face,
        );
        if font.is_invalid() {
            let _ = DeleteDC(dc);
            return None;
        }

        let old_font = SelectObject(dc, font.into());

        let mut measure_rc = RECT::default();
        DrawTextW(
            dc,
            &mut wide,
            &mut measure_rc,
            DT_CALCRECT | DT_NOPREFIX | DT_SINGLELINE,
        );

        let text_w = (measure_rc.right - measure_rc.left + 6).clamp(8, 2048);
        let text_h = (measure_rc.bottom - measure_rc.top + 6).clamp(8, 512);

        let bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: text_w,
                biHeight: -text_h, // top-down DIB
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };

        let mut bits_ptr: *mut c_void = std::ptr::null_mut();
        let Ok(dib) = CreateDIBSection(Some(dc), &bmi, DIB_RGB_COLORS, &mut bits_ptr, None, 0)
        else {
            let _ = SelectObject(dc, old_font);
            let _ = DeleteObject(font.into());
            let _ = DeleteDC(dc);
            return None;
        };

        if bits_ptr.is_null() {
            let _ = DeleteObject(dib.into());
            let _ = SelectObject(dc, old_font);
            let _ = DeleteObject(font.into());
            let _ = DeleteDC(dc);
            return None;
        }

        let old_bmp = SelectObject(dc, dib.into());
        let buf_len = (text_w as usize) * (text_h as usize) * 4;
        std::ptr::write_bytes(bits_ptr as *mut u8, 0, buf_len);

        let _ = SetBkMode(dc, TRANSPARENT);
        let _ = SetTextColor(dc, COLORREF(0x00FF_FFFF));

        let mut draw_rc = RECT {
            left: 2,
            top: 2,
            right: text_w,
            bottom: text_h,
        };
        DrawTextW(dc, &mut wide, &mut draw_rc, DT_NOPREFIX | DT_SINGLELINE);

        let dib_bytes = std::slice::from_raw_parts(bits_ptr as *const u8, buf_len);
        let mask: Vec<u8> = dib_bytes
            .as_chunks::<4>()
            .0
            .iter()
            .map(|px| px[0].max(px[1]).max(px[2]))
            .collect();

        let _ = SelectObject(dc, old_bmp);
        let _ = SelectObject(dc, old_font);
        let _ = DeleteObject(dib.into());
        let _ = DeleteObject(font.into());
        let _ = DeleteDC(dc);

        Some((text_w, text_h, mask))
    }
}

/// Renders Chinese/Latin text using Win32 GDI onto an offscreen 32bpp DIB
/// and alpha-blends it with a subtle dark drop shadow onto `img`.
fn draw_gdi_text(
    img: &mut CapturedImage,
    pos: (f32, f32),
    content: &str,
    font_size: f32,
    color: RgbaColor,
) {
    let height_px = font_size.round().clamp(12.0, 96.0) as i32;
    let Some((text_w, text_h, mask)) = rasterize_gdi_text_mask(content, height_px, 600) else {
        return;
    };

    let ox = pos.0.round() as i32 - 2;
    let oy = pos.1.round() as i32 - 2;

    // Pass 1: subtle 1px dark shadow for legibility on bright backgrounds.
    let shadow = RgbaColor::new(15, 23, 42, 180);
    for ty in 0..text_h {
        for tx in 0..text_w {
            let lum = mask[(ty as usize) * (text_w as usize) + (tx as usize)];
            if lum > 0 {
                blend_pixel(img, ox + tx + 1, oy + ty + 1, shadow, lum as f32 / 255.0);
            }
        }
    }

    // Pass 2: crisp foreground text.
    for ty in 0..text_h {
        for tx in 0..text_w {
            let lum = mask[(ty as usize) * (text_w as usize) + (tx as usize)];
            if lum > 0 {
                blend_pixel(img, ox + tx, oy + ty, color, lum as f32 / 255.0);
            }
        }
    }
}

fn draw_step_number(
    img: &mut CapturedImage,
    center: (f32, f32),
    number: u32,
    radius: f32,
    color: RgbaColor,
) {
    let r = radius.max(10.0);
    let rim = 1.5_f32;
    let pad = (r + rim + 2.0).ceil() as i32;
    let min_x = (center.0.floor() as i32 - pad).max(0);
    let min_y = (center.1.floor() as i32 - pad).max(0);
    let max_x = (center.0.ceil() as i32 + pad + 1).min(img.width as i32);
    let max_y = (center.1.ceil() as i32 + pad + 1).min(img.height as i32);

    let rim_color = RgbaColor::new(255, 255, 255, 255);
    for y in min_y..max_y {
        let dy = (y as f32 + 0.5) - center.1;
        for x in min_x..max_x {
            let dx = (x as f32 + 0.5) - center.0;
            let dist = (dx * dx + dy * dy).sqrt();
            if dist <= r - rim {
                blend_pixel(img, x, y, color, 1.0);
            } else if dist <= r + 0.75 {
                let cov = (r + 0.75 - dist).clamp(0.0, 1.0);
                blend_pixel(img, x, y, rim_color, cov);
            }
        }
    }

    let luma = 0.299 * (color.r as f32) + 0.587 * (color.g as f32) + 0.114 * (color.b as f32);
    let fg = if luma > 180.0 {
        RgbaColor::new(15, 23, 42, 255)
    } else {
        RgbaColor::new(255, 255, 255, 255)
    };

    let digits = number.to_string();
    let scale = if digits.len() >= 3 { 1 } else { 2 };
    let glyph_w = 5 * scale;
    let glyph_h = 7 * scale;
    let gap = scale;
    let total_w = (digits.len() as i32) * glyph_w + ((digits.len().saturating_sub(1)) as i32) * gap;
    let start_x = (center.0 - total_w as f32 * 0.5).round() as i32;
    let start_y = (center.1 - glyph_h as f32 * 0.5).round() as i32;

    for (idx, ch) in digits.bytes().enumerate() {
        if !ch.is_ascii_digit() {
            continue;
        }
        let glyph = DIGIT_FONT_5X7[(ch - b'0') as usize];
        let gx = start_x + (idx as i32) * (glyph_w + gap);
        for (row_idx, row_bits) in glyph.iter().enumerate() {
            for col in 0..5 {
                if (row_bits >> (4 - col)) & 1 == 1 {
                    for sy in 0..scale {
                        for sx in 0..scale {
                            blend_pixel(
                                img,
                                gx + col * scale + sx,
                                start_y + (row_idx as i32) * scale + sy,
                                fg,
                                1.0,
                            );
                        }
                    }
                }
            }
        }
    }
}

/// 5x7 crisp bitmap glyphs for decimal digits `'0'..='9'`.
const DIGIT_FONT_5X7: [[u8; 7]; 10] = [
    [
        0b01110, 0b10001, 0b10011, 0b10101, 0b11001, 0b10001, 0b01110, // 0
    ],
    [
        0b00100, 0b01100, 0b00100, 0b00100, 0b00100, 0b00100, 0b01110, // 1
    ],
    [
        0b01110, 0b10001, 0b00001, 0b00110, 0b01000, 0b10000, 0b11111, // 2
    ],
    [
        0b11110, 0b00001, 0b00001, 0b01110, 0b00001, 0b00001, 0b11110, // 3
    ],
    [
        0b00010, 0b00110, 0b01010, 0b10010, 0b11111, 0b00010, 0b00010, // 4
    ],
    [
        0b11111, 0b10000, 0b11110, 0b00001, 0b00001, 0b10001, 0b01110, // 5
    ],
    [
        0b01110, 0b10000, 0b11110, 0b10001, 0b10001, 0b10001, 0b01110, // 6
    ],
    [
        0b11111, 0b00001, 0b00010, 0b00100, 0b01000, 0b01000, 0b01000, // 7
    ],
    [
        0b01110, 0b10001, 0b10001, 0b01110, 0b10001, 0b10001, 0b01110, // 8
    ],
    [
        0b01110, 0b10001, 0b10001, 0b01111, 0b00001, 0b00001, 0b01110, // 9
    ],
];
