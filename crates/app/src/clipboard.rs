use std::ffi::c_void;
use std::mem::size_of;

use anyhow::{anyhow, Result};
use capture::CapturedImage;
use windows::core::w;
use windows::Win32::Foundation::{GlobalFree, COLORREF, HANDLE, HGLOBAL, RECT};
use windows::Win32::Graphics::Gdi::{
    CreateCompatibleDC, CreateDIBSection, CreateFontW, CreateSolidBrush, DeleteDC, DeleteObject,
    DrawTextW, FillRect, FrameRect, SelectObject, SetBkMode, SetTextColor, ANTIALIASED_QUALITY,
    BITMAPINFO, BITMAPINFOHEADER, BI_RGB, CLIP_DEFAULT_PRECIS, DEFAULT_CHARSET, DEFAULT_PITCH,
    DIB_RGB_COLORS, DT_CALCRECT, DT_LEFT, DT_NOPREFIX, DT_WORDBREAK, FF_SWISS, HBITMAP,
    OUT_DEFAULT_PRECIS, TRANSPARENT,
};
use windows::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, GetClipboardData, IsClipboardFormatAvailable, OpenClipboard,
    SetClipboardData,
};
use windows::Win32::System::Memory::{
    GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock, GMEM_MOVEABLE,
};
use windows::Win32::System::Ole::{CF_DIB, CF_UNICODETEXT};

pub(crate) enum ClipboardContent {
    Image(CapturedImage),
    Text(String),
}

struct ClipboardGuard;
impl ClipboardGuard {
    fn open() -> Result<Self> {
        unsafe {
            OpenClipboard(None)?;
        }
        Ok(Self)
    }
}
impl Drop for ClipboardGuard {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseClipboard();
        }
    }
}

/// Copies UTF-8 text to the Windows clipboard as `CF_UNICODETEXT` (UTF-16LE + NUL).
pub fn copy_text_to_clipboard(text: &str) -> Result<()> {
    let utf16: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
    let byte_len = utf16.len() * std::mem::size_of::<u16>();

    let _guard = ClipboardGuard::open()?;
    unsafe {
        EmptyClipboard()?;
        let hmem: HGLOBAL = GlobalAlloc(GMEM_MOVEABLE, byte_len)?;
        let ptr = GlobalLock(hmem) as *mut u16;
        if ptr.is_null() {
            let _ = GlobalFree(Some(hmem));
            return Err(anyhow!("GlobalLock failed for CF_UNICODETEXT"));
        }
        std::ptr::copy_nonoverlapping(utf16.as_ptr(), ptr, utf16.len());
        let _ = GlobalUnlock(hmem);

        if let Err(e) = SetClipboardData(CF_UNICODETEXT.0 as u32, Some(HANDLE(hmem.0))) {
            let _ = GlobalFree(Some(hmem));
            return Err(e.into());
        }
    }
    Ok(())
}

/// Reads either an image (`CF_DIB`) or plain text (`CF_UNICODETEXT`) from the Windows clipboard.
pub(crate) fn read_clipboard_content() -> Option<ClipboardContent> {
    unsafe {
        if IsClipboardFormatAvailable(CF_DIB.0 as u32).is_ok() {
            if let Ok(_guard) = ClipboardGuard::open() {
                if let Ok(handle) = GetClipboardData(CF_DIB.0 as u32) {
                    let hmem = HGLOBAL(handle.0);
                    let total_size = GlobalSize(hmem);
                    let ptr = GlobalLock(hmem) as *const u8;
                    if !ptr.is_null() && total_size >= size_of::<BITMAPINFOHEADER>() {
                        let bytes = std::slice::from_raw_parts(ptr, total_size);
                        let img = parse_dib_to_image(bytes);
                        let _ = GlobalUnlock(hmem);
                        if let Some(parsed) = img {
                            return Some(ClipboardContent::Image(parsed));
                        }
                    } else if !ptr.is_null() {
                        let _ = GlobalUnlock(hmem);
                    }
                }
            }
        }

        if IsClipboardFormatAvailable(CF_UNICODETEXT.0 as u32).is_ok() {
            if let Ok(_guard) = ClipboardGuard::open() {
                if let Ok(handle) = GetClipboardData(CF_UNICODETEXT.0 as u32) {
                    let hmem = HGLOBAL(handle.0);
                    let byte_len = GlobalSize(hmem);
                    let ptr = GlobalLock(hmem) as *const u16;
                    if !ptr.is_null() && byte_len >= 2 {
                        let max_u16 = byte_len / 2;
                        let slice = std::slice::from_raw_parts(ptr, max_u16);
                        let end = slice.iter().position(|&c| c == 0).unwrap_or(max_u16);
                        let txt = String::from_utf16_lossy(&slice[..end]);
                        let _ = GlobalUnlock(hmem);
                        if !txt.trim().is_empty() {
                            return Some(ClipboardContent::Text(txt));
                        }
                    } else if !ptr.is_null() {
                        let _ = GlobalUnlock(hmem);
                    }
                }
            }
        }
    }
    None
}

unsafe fn parse_dib_to_image(bytes: &[u8]) -> Option<CapturedImage> {
    if bytes.len() < size_of::<BITMAPINFOHEADER>() {
        return None;
    }
    let hdr = std::ptr::read_unaligned(bytes.as_ptr() as *const BITMAPINFOHEADER);
    let w = hdr.biWidth;
    let h_raw = hdr.biHeight;
    let top_down = h_raw < 0;
    let h = h_raw.unsigned_abs();
    if w <= 0 || h == 0 || w > 16384 || h > 16384 {
        return None;
    }
    let w = w as usize;
    let h = h as usize;

    let mut offset = hdr.biSize as usize;
    if hdr.biCompression == 3 {
        // BI_BITFIELDS appends 3 RGB masks right after BITMAPINFOHEADER when biSize == 40.
        if offset == size_of::<BITMAPINFOHEADER>() {
            offset += 12;
        }
    }
    if hdr.biClrUsed > 0 {
        offset += (hdr.biClrUsed as usize) * 4;
    }

    let bpp = hdr.biBitCount as usize;
    if bpp != 32 && bpp != 24 {
        return None;
    }
    let src_stride = (w * bpp).div_ceil(32) * 4;
    let needed = offset.checked_add(src_stride.checked_mul(h)?)?;
    if bytes.len() < needed {
        return None;
    }

    let mut bgra = vec![0u8; w * h * 4];
    for row in 0..h {
        let src_row = if top_down { row } else { h - 1 - row };
        let s_off = offset + src_row * src_stride;
        let d_off = row * w * 4;
        for x in 0..w {
            if bpp == 32 {
                let s = s_off + x * 4;
                let d = d_off + x * 4;
                bgra[d] = bytes[s];
                bgra[d + 1] = bytes[s + 1];
                bgra[d + 2] = bytes[s + 2];
                bgra[d + 3] = 255;
            } else {
                let s = s_off + x * 3;
                let d = d_off + x * 4;
                bgra[d] = bytes[s];
                bgra[d + 1] = bytes[s + 1];
                bgra[d + 2] = bytes[s + 2];
                bgra[d + 3] = 255;
            }
        }
    }
    CapturedImage::new(w as u32, h as u32, bgra).ok()
}

/// Renders clipboard text into a clean dark sticky-note `CapturedImage` ready for desktop pinning.
pub(crate) fn render_text_note_image(text: &str) -> Result<CapturedImage> {
    let trimmed = text.trim();
    let clipped: String = if trimmed.chars().count() > 900 {
        let head: String = trimmed.chars().take(900).collect();
        format!("{head}…")
    } else {
        trimmed.to_string()
    };

    unsafe {
        let hdc = CreateCompatibleDC(None);
        if hdc.is_invalid() {
            return Err(anyhow!("CreateCompatibleDC failed"));
        }
        let font = CreateFontW(
            -18,
            0,
            0,
            0,
            400,
            0,
            0,
            0,
            DEFAULT_CHARSET,
            OUT_DEFAULT_PRECIS,
            CLIP_DEFAULT_PRECIS,
            ANTIALIASED_QUALITY,
            DEFAULT_PITCH.0 as u32 | FF_SWISS.0 as u32,
            w!("Microsoft YaHei UI"),
        );
        let old_f = SelectObject(hdc, font.into());

        let mut wide: Vec<u16> = clipped.encode_utf16().collect();
        let mut calc_rc = RECT {
            left: 0,
            top: 0,
            right: 520,
            bottom: 0,
        };
        let _ = DrawTextW(
            hdc,
            &mut wide,
            &mut calc_rc,
            DT_CALCRECT | DT_LEFT | DT_WORDBREAK | DT_NOPREFIX,
        );

        let pad_x = 18_i32;
        let pad_y = 14_i32;
        let w = (calc_rc.right.clamp(160, 560) + pad_x * 2) as usize;
        let h = (calc_rc.bottom.clamp(36, 620) + pad_y * 2) as usize;

        let bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: w as i32,
                biHeight: -(h as i32),
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bits: *mut c_void = std::ptr::null_mut();
        let Ok(hbmp): windows::core::Result<HBITMAP> =
            CreateDIBSection(Some(hdc), &bmi, DIB_RGB_COLORS, &mut bits, None, 0)
        else {
            let _ = SelectObject(hdc, old_f);
            let _ = DeleteObject(font.into());
            let _ = DeleteDC(hdc);
            return Err(anyhow!("CreateDIBSection failed"));
        };

        let old_b = SelectObject(hdc, hbmp.into());
        let bg = CreateSolidBrush(COLORREF(0x002A_170F));
        let border = CreateSolidBrush(COLORREF(0x00F8_BD38));
        let full_rc = RECT {
            left: 0,
            top: 0,
            right: w as i32,
            bottom: h as i32,
        };
        let _ = FillRect(hdc, &full_rc, bg);
        let _ = FrameRect(hdc, &full_rc, border);
        let _ = SetBkMode(hdc, TRANSPARENT);
        let _ = SetTextColor(hdc, COLORREF(0x00FA_F5F0));

        let mut draw_rc = RECT {
            left: pad_x,
            top: pad_y,
            right: (w as i32) - pad_x,
            bottom: (h as i32) - pad_y,
        };
        let _ = DrawTextW(
            hdc,
            &mut wide,
            &mut draw_rc,
            DT_LEFT | DT_WORDBREAK | DT_NOPREFIX,
        );

        let pixel_slice = std::slice::from_raw_parts(bits as *const u8, w * h * 4);
        let mut bgra = pixel_slice.to_vec();
        for px in bgra.as_chunks_mut::<4>().0 {
            px[3] = 255;
        }

        let _ = SelectObject(hdc, old_b);
        let _ = SelectObject(hdc, old_f);
        let _ = DeleteObject(bg.into());
        let _ = DeleteObject(border.into());
        let _ = DeleteObject(hbmp.into());
        let _ = DeleteObject(font.into());
        let _ = DeleteDC(hdc);

        CapturedImage::new(w as u32, h as u32, bgra).map_err(Into::into)
    }
}

/// Copies a BGRA8 image to the Windows clipboard as `CF_DIB` (bottom-up 32-bit BI_RGB DIB).
pub fn copy_image_to_clipboard(image: &CapturedImage) -> Result<()> {
    let w = image.width as usize;
    let h = image.height as usize;
    if w == 0 || h == 0 {
        return Err(anyhow!("cannot copy empty image to clipboard"));
    }

    let hdr_size = std::mem::size_of::<BITMAPINFOHEADER>();
    let row_bytes = w * 4;
    let pixel_bytes = row_bytes
        .checked_mul(h)
        .ok_or_else(|| anyhow!("clipboard DIB pixel buffer overflow"))?;
    let total_bytes = hdr_size
        .checked_add(pixel_bytes)
        .ok_or_else(|| anyhow!("clipboard DIB total size overflow"))?;

    let header = BITMAPINFOHEADER {
        biSize: hdr_size as u32,
        biWidth: image.width as i32,
        // Positive height = classic bottom-up DIB for maximum Windows clipboard app compatibility.
        biHeight: image.height as i32,
        biPlanes: 1,
        biBitCount: 32,
        biCompression: BI_RGB.0,
        biSizeImage: pixel_bytes as u32,
        ..Default::default()
    };

    let _guard = ClipboardGuard::open()?;
    unsafe {
        EmptyClipboard()?;
        let hmem: HGLOBAL = GlobalAlloc(GMEM_MOVEABLE, total_bytes)?;
        let base = GlobalLock(hmem) as *mut u8;
        if base.is_null() {
            let _ = GlobalFree(Some(hmem));
            return Err(anyhow!("GlobalLock failed for CF_DIB"));
        }

        std::ptr::copy_nonoverlapping(
            &header as *const BITMAPINFOHEADER as *const u8,
            base,
            hdr_size,
        );
        let dst_pixels = base.add(hdr_size);
        for dst_row in 0..h {
            let src_row = h - 1 - dst_row;
            let src_off = src_row * row_bytes;
            let dst_off = dst_row * row_bytes;
            std::ptr::copy_nonoverlapping(
                image.bgra.as_ptr().add(src_off),
                dst_pixels.add(dst_off),
                row_bytes,
            );
        }
        let _ = GlobalUnlock(hmem);

        if let Err(e) = SetClipboardData(CF_DIB.0 as u32, Some(HANDLE(hmem.0))) {
            let _ = GlobalFree(Some(hmem));
            return Err(e.into());
        }
    }
    Ok(())
}
