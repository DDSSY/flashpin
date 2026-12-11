use std::ffi::c_void;
use std::mem::size_of;

use windows::core::w;
use windows::Win32::Foundation::{COLORREF, RECT};
use windows::Win32::Graphics::Gdi::{
    CreateCompatibleDC, CreateDIBSection, CreateFontW, DeleteDC, DeleteObject, DrawTextW,
    SelectObject, SetBkMode, SetTextColor, ANTIALIASED_QUALITY, BITMAPINFO, BITMAPINFOHEADER,
    BI_RGB, CLIP_DEFAULT_PRECIS, DEFAULT_CHARSET, DEFAULT_PITCH, DIB_RGB_COLORS, DT_CALCRECT,
    DT_NOPREFIX, DT_SINGLELINE, FF_SWISS, HBITMAP, OUT_DEFAULT_PRECIS, TRANSPARENT,
};
use windows::Win32::UI::WindowsAndMessaging::{
    DrawIconEx, GetCursorInfo, GetIconInfo, CURSORINFO, CURSOR_SHOWING, DI_NORMAL, ICONINFO,
};

use crate::{CapturedImage, Point};

/// Captures the live mouse cursor (including hotspot & inverting cursors like I-beam)
/// and composites it onto `img` whose top-left corresponds to `origin` in virtual screen coordinates.
pub fn composite_system_cursor(img: &mut CapturedImage, origin: Point) {
    unsafe {
        let mut ci = CURSORINFO {
            cbSize: size_of::<CURSORINFO>() as u32,
            ..Default::default()
        };
        if GetCursorInfo(&mut ci).is_err() || (ci.flags.0 & CURSOR_SHOWING.0) == 0 {
            return;
        }
        let Some(hcursor) = (!ci.hCursor.is_invalid()).then_some(ci.hCursor) else {
            return;
        };

        let mut ii = ICONINFO::default();
        if GetIconInfo(hcursor.into(), &mut ii).is_err() {
            return;
        }
        let hot_x = ii.xHotspot as i32;
        let hot_y = ii.yHotspot as i32;
        if !ii.hbmColor.is_invalid() {
            let _ = DeleteObject(ii.hbmColor.into());
        }
        if !ii.hbmMask.is_invalid() {
            let _ = DeleteObject(ii.hbmMask.into());
        }

        let size = 64_i32;
        let Ok(black) = render_cursor_on_bg(hcursor.into(), size, [0, 0, 0, 255]) else {
            return;
        };
        let Ok(white) = render_cursor_on_bg(hcursor.into(), size, [255, 255, 255, 255]) else {
            return;
        };

        let dst_x0 = ci.ptScreenPos.x - origin.x - hot_x;
        let dst_y0 = ci.ptScreenPos.y - origin.y - hot_y;
        let img_w = img.width as i32;
        let img_h = img.height as i32;

        for cy in 0..size {
            let dy = dst_y0 + cy;
            if dy < 0 || dy >= img_h {
                continue;
            }
            for cx in 0..size {
                let dx = dst_x0 + cx;
                if dx < 0 || dx >= img_w {
                    continue;
                }
                let si = ((cy * size + cx) * 4) as usize;
                let di = ((dy * img_w + dx) * 4) as usize;

                // Dual-background probing distinguishes opaque/alpha pixels from XOR/inverted cursors.
                let bk = &black[si..si + 4];
                let wh = &white[si..si + 4];

                if bk[0] == wh[0] && bk[1] == wh[1] && bk[2] == wh[2] {
                    // Unchanged if bk==0 && wh==255 isn't here; bk==wh means fully opaque!
                    img.bgra[di] = bk[0];
                    img.bgra[di + 1] = bk[1];
                    img.bgra[di + 2] = bk[2];
                } else if wh[0] < bk[0] && wh[1] < bk[1] && wh[2] < bk[2] {
                    // Inverted/XOR pixel (e.g. I-beam cursor): invert underlying destination RGB.
                    img.bgra[di] = 255 - img.bgra[di];
                    img.bgra[di + 1] = 255 - img.bgra[di + 1];
                    img.bgra[di + 2] = 255 - img.bgra[di + 2];
                } else {
                    // Standard alpha-blended cursor: diff = (white_bg_out - black_bg_out) == (1 - alpha) * 255.
                    let inv_a = (((wh[0] as u16 - bk[0] as u16)
                        + (wh[1] as u16 - bk[1] as u16)
                        + (wh[2] as u16 - bk[2] as u16))
                        / 3)
                    .min(255);
                    if inv_a == 255 {
                        continue;
                    }
                    for (dst, &src) in img.bgra[di..di + 3].iter_mut().zip(&bk[..3]) {
                        let out = (src as u16 + (*dst as u16 * inv_a) / 255).min(255);
                        *dst = out as u8;
                    }
                }
            }
        }
    }
}

unsafe fn render_cursor_on_bg(
    hicon: windows::Win32::UI::WindowsAndMessaging::HICON,
    size: i32,
    bg_bgra: [u8; 4],
) -> Result<Vec<u8>, ()> {
    let hdc = CreateCompatibleDC(None);
    if hdc.is_invalid() {
        return Err(());
    }

    let bmi = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: size,
            biHeight: -size,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };

    let mut bits: *mut c_void = std::ptr::null_mut();
    let hbmp: HBITMAP = CreateDIBSection(Some(hdc), &bmi, DIB_RGB_COLORS, &mut bits, None, 0)
        .map_err(|_| {
            let _ = DeleteDC(hdc);
        })?;
    if bits.is_null() {
        let _ = DeleteObject(hbmp.into());
        let _ = DeleteDC(hdc);
        return Err(());
    }

    let len = (size * size * 4) as usize;
    let slice = std::slice::from_raw_parts_mut(bits as *mut u8, len);
    for px in slice.as_chunks_mut::<4>().0 {
        *px = bg_bgra;
    }

    let old = SelectObject(hdc, hbmp.into());
    let _ = DrawIconEx(hdc, 0, 0, hicon, size, size, 0, None, DI_NORMAL);
    let _ = SelectObject(hdc, old);

    let out = slice.to_vec();
    let _ = DeleteObject(hbmp.into());
    let _ = DeleteDC(hdc);
    Ok(out)
}

/// Paints a translucent expanding mouse-click ripple at `cursor_screen` onto `img`.
pub fn draw_click_ripple(
    img: &mut CapturedImage,
    img_origin: Point,
    cursor_screen: Point,
    progress: f32,
    right_button: bool,
) {
    let p = progress.clamp(0.0, 1.0);
    let cx = (cursor_screen.x - img_origin.x) as f32 + 0.5;
    let cy = (cursor_screen.y - img_origin.y) as f32 + 0.5;
    let radius = 8.0 + p * 20.0;
    let alpha = ((1.0 - p) * 0.85).clamp(0.0, 1.0);
    if alpha <= 0.02 {
        return;
    }

    // BGRA colors: warm orange/amber for primary click, cyan for right-click.
    let (rb, rg, rr) = if right_button {
        (248.0_f32, 189.0_f32, 56.0_f32)
    } else {
        (22.0_f32, 115.0_f32, 249.0_f32)
    };

    let pad = (radius + 3.0).ceil() as i32;
    let min_x = (cx.floor() as i32 - pad).max(0);
    let min_y = (cy.floor() as i32 - pad).max(0);
    let max_x = (cx.ceil() as i32 + pad + 1).min(img.width as i32);
    let max_y = (cy.ceil() as i32 + pad + 1).min(img.height as i32);

    let ring_half = 1.6_f32;
    let stride = img.width as usize;
    for y in min_y..max_y {
        let dy = (y as f32 + 0.5) - cy;
        for x in min_x..max_x {
            let dx = (x as f32 + 0.5) - cx;
            let dist = (dx * dx + dy * dy).sqrt();
            let ring_dist = (dist - radius).abs();
            if ring_dist <= ring_half + 0.8 {
                let cov = (ring_half + 0.8 - ring_dist).clamp(0.0, 1.0) * alpha;
                let inv = 1.0 - cov;
                let idx = ((y as usize) * stride + (x as usize)) * 4;
                if idx + 4 <= img.bgra.len() {
                    img.bgra[idx] = (rb * cov + img.bgra[idx] as f32 * inv).round() as u8;
                    img.bgra[idx + 1] = (rg * cov + img.bgra[idx + 1] as f32 * inv).round() as u8;
                    img.bgra[idx + 2] = (rr * cov + img.bgra[idx + 2] as f32 * inv).round() as u8;
                }
            }
        }
    }
}

/// Draws a dark rounded keystroke pill centered near the bottom edge of `img`.
pub fn draw_keystroke_hud(img: &mut CapturedImage, label: &str) {
    let trimmed = label.trim();
    if trimmed.is_empty() || img.width < 64 || img.height < 48 {
        return;
    }
    let mut wide: Vec<u16> = trimmed.encode_utf16().collect();
    if wide.is_empty() {
        return;
    }

    unsafe {
        let dc = CreateCompatibleDC(None);
        if dc.is_invalid() {
            return;
        }
        let font_face = if std::path::Path::new(r"C:\Windows\Fonts\NotoSansSC-VF.ttf").exists() {
            w!("Noto Sans SC")
        } else {
            w!("Microsoft YaHei UI")
        };
        let font = CreateFontW(
            -18,
            0,
            0,
            0,
            600,
            0,
            0,
            0,
            DEFAULT_CHARSET,
            OUT_DEFAULT_PRECIS,
            CLIP_DEFAULT_PRECIS,
            ANTIALIASED_QUALITY,
            DEFAULT_PITCH.0 as u32 | FF_SWISS.0 as u32,
            font_face,
        );
        if font.is_invalid() {
            let _ = DeleteDC(dc);
            return;
        }
        let old_font = SelectObject(dc, font.into());
        let mut measure_rc = RECT::default();
        DrawTextW(
            dc,
            &mut wide,
            &mut measure_rc,
            DT_CALCRECT | DT_NOPREFIX | DT_SINGLELINE,
        );
        let text_w = (measure_rc.right - measure_rc.left + 4).clamp(16, img.width as i32 - 24);
        let text_h = (measure_rc.bottom - measure_rc.top + 4).clamp(14, 48);

        let bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: text_w,
                biHeight: -text_h,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bits: *mut c_void = std::ptr::null_mut();
        let Ok(dib) = CreateDIBSection(Some(dc), &bmi, DIB_RGB_COLORS, &mut bits, None, 0) else {
            let _ = SelectObject(dc, old_font);
            let _ = DeleteObject(font.into());
            let _ = DeleteDC(dc);
            return;
        };
        if bits.is_null() {
            let _ = DeleteObject(dib.into());
            let _ = SelectObject(dc, old_font);
            let _ = DeleteObject(font.into());
            let _ = DeleteDC(dc);
            return;
        }
        let old_bmp = SelectObject(dc, dib.into());
        let len = (text_w as usize) * (text_h as usize) * 4;
        std::ptr::write_bytes(bits as *mut u8, 0, len);
        let _ = SetBkMode(dc, TRANSPARENT);
        let _ = SetTextColor(dc, COLORREF(0x00FF_FFFF));
        let mut draw_rc = RECT {
            left: 2,
            top: 2,
            right: text_w,
            bottom: text_h,
        };
        DrawTextW(dc, &mut wide, &mut draw_rc, DT_NOPREFIX | DT_SINGLELINE);

        let pill_pad_x = 12_i32;
        let pill_pad_y = 6_i32;
        let pill_w = (text_w + pill_pad_x * 2).min(img.width as i32 - 8);
        let pill_h = (text_h + pill_pad_y * 2).min(img.height as i32 - 8);
        let pill_x0 = ((img.width as i32) - pill_w) / 2;
        let pill_y0 = (img.height as i32 - pill_h - 14).max(4);
        let radius = 10.0_f32.min(pill_h as f32 * 0.5);

        let stride = img.width as usize;
        for py in 0..pill_h {
            let y = pill_y0 + py;
            if y < 0 || y >= img.height as i32 {
                continue;
            }
            for px in 0..pill_w {
                let x = pill_x0 + px;
                if x < 0 || x >= img.width as i32 {
                    continue;
                }
                let rx = if (px as f32 + 0.5) < radius {
                    radius - (px as f32 + 0.5)
                } else if (px as f32 + 0.5) > (pill_w as f32 - radius) {
                    (px as f32 + 0.5) - (pill_w as f32 - radius)
                } else {
                    0.0
                };
                let ry = if (py as f32 + 0.5) < radius {
                    radius - (py as f32 + 0.5)
                } else if (py as f32 + 0.5) > (pill_h as f32 - radius) {
                    (py as f32 + 0.5) - (pill_h as f32 - radius)
                } else {
                    0.0
                };
                let corner_dist = (rx * rx + ry * ry).sqrt();
                if corner_dist <= radius + 0.5 {
                    let cov = ((radius + 0.5 - corner_dist).clamp(0.0, 1.0)) * 0.84;
                    let inv = 1.0 - cov;
                    let idx = ((y as usize) * stride + (x as usize)) * 4;
                    let is_border = corner_dist > radius - 1.2
                        || px == 0
                        || px == pill_w - 1
                        || py == 0
                        || py == pill_h - 1;
                    let (tb, tg, tr) = if is_border {
                        (96.0_f32, 84.0_f32, 72.0_f32)
                    } else {
                        (32.0_f32, 23.0_f32, 18.0_f32)
                    };
                    img.bgra[idx] = (tb * cov + img.bgra[idx] as f32 * inv).round() as u8;
                    img.bgra[idx + 1] = (tg * cov + img.bgra[idx + 1] as f32 * inv).round() as u8;
                    img.bgra[idx + 2] = (tr * cov + img.bgra[idx + 2] as f32 * inv).round() as u8;
                }
            }
        }

        let dib_bytes = std::slice::from_raw_parts(bits as *const u8, len);
        let text_ox = pill_x0 + (pill_w - text_w) / 2;
        let text_oy = pill_y0 + (pill_h - text_h) / 2;
        for ty in 0..text_h {
            let dy = text_oy + ty;
            if dy < 0 || dy >= img.height as i32 {
                continue;
            }
            for tx in 0..text_w {
                let dx = text_ox + tx;
                if dx < 0 || dx >= img.width as i32 {
                    continue;
                }
                let si = ((ty as usize) * (text_w as usize) + (tx as usize)) * 4;
                let lum = dib_bytes[si].max(dib_bytes[si + 1]).max(dib_bytes[si + 2]);
                if lum > 0 {
                    let a = lum as f32 / 255.0;
                    let inv = 1.0 - a;
                    let di = ((dy as usize) * stride + (dx as usize)) * 4;
                    img.bgra[di] = (255.0 * a + img.bgra[di] as f32 * inv).round() as u8;
                    img.bgra[di + 1] = (255.0 * a + img.bgra[di + 1] as f32 * inv).round() as u8;
                    img.bgra[di + 2] = (255.0 * a + img.bgra[di + 2] as f32 * inv).round() as u8;
                }
            }
        }

        let _ = SelectObject(dc, old_bmp);
        let _ = SelectObject(dc, old_font);
        let _ = DeleteObject(dib.into());
        let _ = DeleteObject(font.into());
        let _ = DeleteDC(dc);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn draw_keystroke_hud_paints_bottom_pill() {
        let mut img = CapturedImage::new_filled(320, 180, [240, 240, 240, 255]).unwrap();
        draw_keystroke_hud(&mut img, "Ctrl+Shift+A");
        let sample = (152 * 320 + 160) * 4;
        assert!(img.bgra[sample] < 200);
        assert_eq!(&img.bgra[0..3], &[240, 240, 240]);
    }
}
