use std::ffi::c_void;
use std::sync::OnceLock;

use capture::enumerate_monitors;
use windows::core::w;
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::{
    DwmSetWindowAttribute, DWMWA_BORDER_COLOR, DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND,
};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, BitBlt, CreateCompatibleBitmap, CreateCompatibleDC, CreateFontW, CreatePen,
    CreateSolidBrush, DeleteDC, DeleteObject, DrawTextW, Ellipse, EndPaint, FillRect, FrameRect,
    SelectObject, SetBkMode, SetTextColor, ANTIALIASED_QUALITY, CLEARTYPE_QUALITY,
    CLIP_DEFAULT_PRECIS, DEFAULT_CHARSET, DEFAULT_PITCH, DT_CENTER, DT_END_ELLIPSIS, DT_LEFT,
    DT_NOPREFIX, DT_SINGLELINE, DT_VCENTER, FF_SWISS, OUT_DEFAULT_PRECIS, PAINTSTRUCT, PS_SOLID,
    SRCCOPY, TRANSPARENT,
};
use windows::Win32::System::DataExchange::COPYDATASTRUCT;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, FindWindowW, GetClientRect,
    GetMessageW, GetWindowLongPtrW, KillTimer, PostQuitMessage, RegisterClassW,
    SendMessageTimeoutW, SetLayeredWindowAttributes, SetTimer, SetWindowLongPtrW, SetWindowPos,
    ShowWindow, TranslateMessage, GWLP_USERDATA, HWND_TOPMOST, LWA_ALPHA, MSG, SMTO_ABORTIFHUNG,
    SWP_NOACTIVATE, SWP_SHOWWINDOW, SW_SHOWNOACTIVATE, WM_COPYDATA, WM_DESTROY, WM_ERASEBKGND,
    WM_PAINT, WM_TIMER, WNDCLASSW, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW,
    WS_EX_TOPMOST, WS_EX_TRANSPARENT, WS_POPUP,
};

pub(crate) const TOAST_COPYDATA_TAG: usize = 0x5058_5453;

struct ToastPayload {
    title: String,
    body: String,
    scale: f32,
}

/// Displays a sleek non-activating, click-through desktop toast near the bottom-right corner
/// for 1.8 seconds without ever stealing window focus, forwarding via `WM_COPYDATA` to the
/// resident tray window when active so short-lived CLI/snip processes do not cut off the toast.
pub(crate) fn show_desktop_toast(title: &str, body: &str) {
    unsafe {
        if let Ok(tray_hwnd) = FindWindowW(w!("FlashPinTrayWindowClass"), None) {
            if !tray_hwnd.is_invalid() {
                let wire = format!("{title}\n{body}");
                let bytes = wire.as_bytes();
                let cds = COPYDATASTRUCT {
                    dwData: TOAST_COPYDATA_TAG,
                    cbData: bytes.len() as u32,
                    lpData: bytes.as_ptr() as *mut c_void,
                };
                let mut res = 0usize;
                let ok = SendMessageTimeoutW(
                    tray_hwnd,
                    WM_COPYDATA,
                    WPARAM(0),
                    LPARAM(&cds as *const COPYDATASTRUCT as isize),
                    SMTO_ABORTIFHUNG,
                    250,
                    Some(&mut res),
                );
                if ok.0 != 0 {
                    return;
                }
            }
        }
    }
    show_desktop_toast_local(title, body);
}

/// Displays the HiDPI double-buffered Fluent toast window on a detached thread in the current process.
pub(crate) fn show_desktop_toast_local(title: &str, body: &str) {
    let payload = ToastPayload {
        title: title.to_string(),
        body: body.to_string(),
        scale: 1.0,
    };
    let _ = std::thread::Builder::new()
        .name("flashpin-toast".into())
        .spawn(move || unsafe {
            let Ok(hmod) = GetModuleHandleW(None) else {
                return;
            };
            let cls = w!("FlashPinDesktopToastClass");
            let wc = WNDCLASSW {
                lpfnWndProc: Some(toast_wnd_proc),
                hInstance: hmod.into(),
                lpszClassName: cls,
                ..Default::default()
            };
            let _ = RegisterClassW(&wc);

            let work = enumerate_monitors()
                .ok()
                .and_then(|list| {
                    list.iter()
                        .find(|m| m.is_primary)
                        .or_else(|| list.first())
                        .map(|m| m.work_rect)
                })
                .unwrap_or_else(|| capture::Rect::new(0, 0, 1280, 720));

            let ex = WS_EX_LAYERED
                | WS_EX_TRANSPARENT
                | WS_EX_TOOLWINDOW
                | WS_EX_NOACTIVATE
                | WS_EX_TOPMOST;
            let Ok(hwnd) = CreateWindowExW(
                ex,
                cls,
                w!(""),
                WS_POPUP,
                work.right() - 360,
                work.bottom() - 84,
                1,
                1,
                None,
                None,
                Some(hmod.into()),
                None,
            ) else {
                return;
            };

            let dpi = GetDpiForWindow(hwnd);
            let scale = if dpi >= 96 { dpi as f32 / 96.0 } else { 1.0 };
            let w_px = (348.0 * scale).round() as i32;
            let h_px = (74.0 * scale).round() as i32;
            let margin = (18.0 * scale).round() as i32;
            let x = work.right() - w_px - margin;
            let y = work.bottom() - h_px - margin;

            let mut boxed = Box::new(payload);
            boxed.scale = scale;
            SetWindowLongPtrW(
                hwnd,
                GWLP_USERDATA,
                (&*boxed as *const ToastPayload) as isize,
            );

            let corner_pref: u32 = DWMWCP_ROUND.0 as u32;
            let _ = DwmSetWindowAttribute(
                hwnd,
                DWMWA_WINDOW_CORNER_PREFERENCE,
                &corner_pref as *const u32 as *const _,
                std::mem::size_of::<u32>() as u32,
            );
            let dwm_border = COLORREF(0x00E5_E5E5);
            let _ = DwmSetWindowAttribute(
                hwnd,
                DWMWA_BORDER_COLOR,
                &dwm_border as *const COLORREF as *const _,
                std::mem::size_of::<COLORREF>() as u32,
            );
            let _ = SetLayeredWindowAttributes(hwnd, COLORREF(0), 248, LWA_ALPHA);
            let _ = SetWindowPos(
                hwnd,
                Some(HWND_TOPMOST),
                x,
                y,
                w_px,
                h_px,
                SWP_NOACTIVATE | SWP_SHOWWINDOW,
            );
            let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
            let _ = SetTimer(Some(hwnd), 1, 1800, None);

            let mut msg = MSG::default();
            while GetMessageW(&mut msg, None, 0, 0).as_bool() {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
            drop(boxed);
        });
}

unsafe extern "system" fn toast_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_ERASEBKGND => LRESULT(1),
        WM_TIMER => {
            let _ = KillTimer(Some(hwnd), 1);
            let _ = DestroyWindow(hwnd);
            LRESULT(0)
        }
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            let hdc = BeginPaint(hwnd, &mut ps);
            let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const ToastPayload;
            let mut rc = RECT::default();
            let _ = GetClientRect(hwnd, &mut rc);
            let w = (rc.right - rc.left).max(1);
            let h = (rc.bottom - rc.top).max(1);

            let mem_dc = CreateCompatibleDC(Some(hdc));
            let mem_bmp = CreateCompatibleBitmap(hdc, w, h);
            let old_bmp = SelectObject(mem_dc, mem_bmp.into());

            let scale = if !ptr.is_null() { (*ptr).scale } else { 1.0 };
            let sc = |v: f32| (v * scale).round() as i32;

            let bg = CreateSolidBrush(COLORREF(0x00FF_FFFF));
            let accent = CreateSolidBrush(COLORREF(0x000F_7B0F)); // #0F7B0F WinUI 3 Green in BGR
            let border = CreateSolidBrush(COLORREF(0x00E5_E5E5));
            let _ = FillRect(mem_dc, &rc, bg);
            let _ = FrameRect(mem_dc, &rc, border);

            let badge_pen = CreatePen(PS_SOLID, 1, COLORREF(0x000F_7B0F));
            let old_pen = SelectObject(mem_dc, badge_pen.into());
            let old_brush = SelectObject(mem_dc, accent.into());
            let b_left = sc(16.0);
            let b_top = sc(22.0);
            let b_size = sc(28.0);
            let _ = Ellipse(mem_dc, b_left, b_top, b_left + b_size, b_top + b_size);
            let _ = SelectObject(mem_dc, old_brush);
            let _ = SelectObject(mem_dc, old_pen);
            let _ = DeleteObject(badge_pen.into());

            let _ = SetBkMode(mem_dc, TRANSPARENT);
            let icon_font = CreateFontW(
                -sc(14.5).max(11),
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
                w!("Segoe Fluent Icons"),
            );
            let old_icf = SelectObject(mem_dc, icon_font.into());
            let _ = SetTextColor(mem_dc, COLORREF(0x00FF_FFFF));
            let mut ic_rc = RECT {
                left: b_left,
                top: b_top,
                right: b_left + b_size,
                bottom: b_top + b_size,
            };
            let mut w_chk: Vec<u16> = "\u{E73E}".encode_utf16().collect();
            let _ = DrawTextW(
                mem_dc,
                &mut w_chk,
                &mut ic_rc,
                DT_CENTER | DT_SINGLELINE | DT_VCENTER | DT_NOPREFIX,
            );
            let _ = SelectObject(mem_dc, old_icf);
            let _ = DeleteObject(icon_font.into());

            if !ptr.is_null() {
                let payload = &*ptr;
                static HAS_NOTO: OnceLock<bool> = OnceLock::new();
                let has_noto = *HAS_NOTO.get_or_init(|| {
                    std::path::Path::new(r"C:\Windows\Fonts\NotoSansSC-VF.ttf").exists()
                });
                let text_face = if has_noto {
                    w!("Noto Sans SC")
                } else {
                    w!("Microsoft YaHei UI")
                };
                let title_font = CreateFontW(
                    -sc(14.5).max(12),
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
                    CLEARTYPE_QUALITY,
                    DEFAULT_PITCH.0 as u32 | FF_SWISS.0 as u32,
                    text_face,
                );
                let body_font = CreateFontW(
                    -sc(12.5).max(11),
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
                    CLEARTYPE_QUALITY,
                    DEFAULT_PITCH.0 as u32 | FF_SWISS.0 as u32,
                    text_face,
                );

                let old_f = SelectObject(mem_dc, title_font.into());
                let _ = SetTextColor(mem_dc, COLORREF(0x001A_1A1A));
                let mut t_rc = RECT {
                    left: sc(56.0),
                    top: sc(14.0),
                    right: w - sc(14.0),
                    bottom: sc(36.0),
                };
                let mut w_title: Vec<u16> = payload.title.encode_utf16().collect();
                let _ = DrawTextW(
                    mem_dc,
                    &mut w_title,
                    &mut t_rc,
                    DT_LEFT | DT_SINGLELINE | DT_NOPREFIX | DT_END_ELLIPSIS,
                );

                SelectObject(mem_dc, body_font.into());
                let _ = SetTextColor(mem_dc, COLORREF(0x005C_5C5C));
                let mut b_rc = RECT {
                    left: sc(56.0),
                    top: sc(38.0),
                    right: w - sc(14.0),
                    bottom: sc(60.0),
                };
                let mut w_body: Vec<u16> = payload.body.encode_utf16().collect();
                let _ = DrawTextW(
                    mem_dc,
                    &mut w_body,
                    &mut b_rc,
                    DT_LEFT | DT_SINGLELINE | DT_NOPREFIX | DT_END_ELLIPSIS,
                );

                let _ = SelectObject(mem_dc, old_f);
                let _ = DeleteObject(title_font.into());
                let _ = DeleteObject(body_font.into());
            }

            let _ = BitBlt(hdc, 0, 0, w, h, Some(mem_dc), 0, 0, SRCCOPY);
            let _ = SelectObject(mem_dc, old_bmp);
            let _ = DeleteObject(mem_bmp.into());
            let _ = DeleteDC(mem_dc);

            let _ = DeleteObject(bg.into());
            let _ = DeleteObject(accent.into());
            let _ = DeleteObject(border.into());
            let _ = EndPaint(hwnd, &ps);
            LRESULT(0)
        }
        WM_DESTROY => {
            PostQuitMessage(0);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}
