use windows::Win32::Graphics::Gdi::{
    BitBlt, CreateCompatibleBitmap, CreateCompatibleDC, DeleteDC, DeleteObject, GetDC, GetDIBits,
    ReleaseDC, SelectObject, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, CAPTUREBLT, DIB_RGB_COLORS,
    HBITMAP, HDC, HGDIOBJ, SRCCOPY,
};

use crate::{CaptureError, CapturedImage, Rect, Result};

struct ScreenDc(HDC);
impl Drop for ScreenDc {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            unsafe {
                let _ = ReleaseDC(None, self.0);
            }
        }
    }
}

struct MemDc(HDC);
impl Drop for MemDc {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            unsafe {
                let _ = DeleteDC(self.0);
            }
        }
    }
}

struct BitmapGuard(HBITMAP);
impl Drop for BitmapGuard {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            unsafe {
                let _ = DeleteObject(self.0.into());
            }
        }
    }
}

struct SelectedObjGuard {
    hdc: HDC,
    prev: HGDIOBJ,
}
impl Drop for SelectedObjGuard {
    fn drop(&mut self) {
        if !self.hdc.is_invalid() && !self.prev.is_invalid() {
            unsafe {
                SelectObject(self.hdc, self.prev);
            }
        }
    }
}

/// Captures any virtual-desktop rectangle (including multi-monitor spanning & negative coordinates)
/// using Win32 GDI `BitBlt` into a top-down 32-bit BGRA buffer.
pub fn capture_rect_gdi(rect: Rect) -> Result<CapturedImage> {
    if !rect.is_valid() {
        return Err(CaptureError::InvalidRect(rect));
    }

    unsafe {
        let screen_dc = ScreenDc(GetDC(None));
        if screen_dc.0.is_invalid() {
            return Err(CaptureError::Other("GetDC(NULL) failed".into()));
        }

        let mem_dc = MemDc(CreateCompatibleDC(Some(screen_dc.0)));
        if mem_dc.0.is_invalid() {
            return Err(CaptureError::Other("CreateCompatibleDC failed".into()));
        }

        let bitmap = BitmapGuard(CreateCompatibleBitmap(screen_dc.0, rect.width, rect.height));
        if bitmap.0.is_invalid() {
            return Err(CaptureError::Other("CreateCompatibleBitmap failed".into()));
        }

        let prev = SelectObject(mem_dc.0, bitmap.0.into());
        let _sel_guard = SelectedObjGuard {
            hdc: mem_dc.0,
            prev,
        };

        if BitBlt(
            mem_dc.0,
            0,
            0,
            rect.width,
            rect.height,
            Some(screen_dc.0),
            rect.x,
            rect.y,
            SRCCOPY | CAPTUREBLT,
        )
        .is_err()
        {
            // Some desktop/DWM configurations deny CAPTUREBLT; retry with plain SRCCOPY.
            BitBlt(
                mem_dc.0,
                0,
                0,
                rect.width,
                rect.height,
                Some(screen_dc.0),
                rect.x,
                rect.y,
                SRCCOPY,
            )?;
        }

        let mut bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: rect.width,
                // Negative height requests top-down DIB directly.
                biHeight: -rect.height,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };

        let byte_len = (rect.width as usize)
            .checked_mul(rect.height as usize)
            .and_then(|n| n.checked_mul(4))
            .ok_or_else(|| CaptureError::Other("DIB buffer size overflow".into()))?;
        let mut bgra = vec![0u8; byte_len];

        let scanlines = GetDIBits(
            mem_dc.0,
            bitmap.0,
            0,
            rect.height as u32,
            Some(bgra.as_mut_ptr() as *mut _),
            &mut bmi,
            DIB_RGB_COLORS,
        );
        if scanlines == 0 {
            return Err(CaptureError::Other("GetDIBits returned 0 scanlines".into()));
        }

        // GDI BitBlt leaves alpha channel 0 on some desktop surfaces; force opaque alpha 255.
        for px in bgra.as_chunks_mut::<4>().0 {
            px[3] = 255;
        }

        CapturedImage::new(rect.width as u32, rect.height as u32, bgra)
    }
}
