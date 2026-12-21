use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU32, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use anyhow::anyhow;
use capture::{
    capture_rect, CaptureBackend, CapturedImage, Rect, ScrollDirection, ScrollStitcher,
    StitchOutcome,
};
use eframe::egui;
use egui::{
    ColorImage, Key, Margin, RichText, TextureHandle, TextureOptions, Vec2, ViewportCommand,
};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use windows::core::w;
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, CreatePen, CreateSolidBrush, DeleteObject, EndPaint, Rectangle, SelectObject,
    HBRUSH, PAINTSTRUCT, PS_SOLID,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, SendInput, INPUT, INPUT_0, INPUT_MOUSE, MOUSEEVENTF_HWHEEL,
    MOUSEEVENTF_WHEEL, MOUSEINPUT, VK_ESCAPE, VK_LBUTTON, VK_RBUTTON, VK_SPACE,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetClientRect, GetCursorPos,
    GetMessageW, PostMessageW, PostQuitMessage, RegisterClassW, SetCursorPos,
    SetLayeredWindowAttributes, SetWindowDisplayAffinity, SetWindowPos, ShowWindow,
    TranslateMessage, HWND_TOPMOST, LWA_COLORKEY, MSG, SWP_NOACTIVATE, SWP_SHOWWINDOW,
    SW_SHOWNOACTIVATE, WDA_EXCLUDEFROMCAPTURE, WM_CLOSE, WM_DESTROY, WM_ERASEBKGND, WM_PAINT,
    WNDCLASSW, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_EX_TRANSPARENT,
    WS_POPUP, WS_VISIBLE,
};

use crate::icons::{action_pill_button, apply_polished_dark_theme, IconKind};
use crate::overlay::install_cjk_fonts;
use crate::theme::{self, ButtonTone};

const MAX_AUTO_SCROLL_STEPS: usize = 15;
const BORDER_CHROMA_KEY: COLORREF = COLORREF(0x00FF_00FF); // Magenta key
const BORDER_CYAN_COLOR: COLORREF = COLORREF(0x00F8_BD38); // RGB(56, 189, 248) in BGR

/// Final outcome returned when the scrolling capture controller exits.
#[derive(Debug, Clone)]
pub enum ScrollFinishAction {
    CopyImage(CapturedImage),
    PinImage {
        image: CapturedImage,
        screen_rect: Rect,
    },
    PinAndOcr {
        image: CapturedImage,
        screen_rect: Rect,
    },
    SaveImage(CapturedImage),
    Cancelled,
}

pub struct ScrollWindowOptions {
    pub capture_rect: Rect,
    pub desktop_rect: Rect,
    pub auto_scroll_default: bool,
    pub initial_direction: ScrollDirection,
}

struct SharedScrollState {
    preview_rgba: Option<(usize, usize, Vec<u8>)>,
    preview_rev: u64,
    total_width: u32,
    total_height: u32,
    frame_count: usize,
    last_added_rows: Option<u32>,
    status: String,
    final_image: Option<CapturedImage>,
}

struct ScrollBorderGuard {
    hwnd_raw: isize,
    thread: Option<JoinHandle<()>>,
}

impl ScrollBorderGuard {
    fn spawn(capture_rect: Rect) -> Self {
        let (tx, rx) = mpsc::channel::<isize>();
        let thread = thread::spawn(move || {
            run_border_outline_loop(capture_rect, tx);
        });
        let hwnd_raw = rx.recv_timeout(Duration::from_millis(600)).unwrap_or(0);
        Self {
            hwnd_raw,
            thread: Some(thread),
        }
    }
}

impl Drop for ScrollBorderGuard {
    fn drop(&mut self) {
        if self.hwnd_raw != 0 {
            let hwnd = HWND(self.hwnd_raw as *mut _);
            unsafe {
                let _ = PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
            }
        }
        if let Some(h) = self.thread.take() {
            let _ = h.join();
        }
    }
}

fn run_border_outline_loop(capture_rect: Rect, ready_tx: mpsc::Sender<isize>) {
    unsafe {
        let Ok(hmod) = GetModuleHandleW(None) else {
            let _ = ready_tx.send(0);
            return;
        };
        let class_name = w!("FlashPinScrollBorderClass");
        let wc = WNDCLASSW {
            lpfnWndProc: Some(border_wnd_proc),
            hInstance: hmod.into(),
            hbrBackground: CreateSolidBrush(BORDER_CHROMA_KEY),
            lpszClassName: class_name,
            ..Default::default()
        };
        let _ = RegisterClassW(&wc);

        let pad = 3_i32;
        let bx = capture_rect.x - pad;
        let by = capture_rect.y - pad;
        let bw = (capture_rect.width + pad * 2).max(12);
        let bh = (capture_rect.height + pad * 2).max(12);

        let ex_style =
            WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_TOPMOST;
        let Ok(hwnd) = CreateWindowExW(
            ex_style,
            class_name,
            w!(""),
            WS_POPUP | WS_VISIBLE,
            bx,
            by,
            bw,
            bh,
            None,
            None,
            Some(hmod.into()),
            None,
        ) else {
            let _ = ready_tx.send(0);
            return;
        };

        let _ = SetLayeredWindowAttributes(hwnd, BORDER_CHROMA_KEY, 255, LWA_COLORKEY);
        let _ = SetWindowDisplayAffinity(hwnd, WDA_EXCLUDEFROMCAPTURE);
        let _ = SetWindowPos(
            hwnd,
            Some(HWND_TOPMOST),
            bx,
            by,
            bw,
            bh,
            SWP_NOACTIVATE | SWP_SHOWWINDOW,
        );
        let _ = ready_tx.send(hwnd.0 as isize);

        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}

unsafe extern "system" fn border_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_ERASEBKGND => LRESULT(1),
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            let hdc = BeginPaint(hwnd, &mut ps);
            let mut rc = RECT::default();
            let _ = GetClientRect(hwnd, &mut rc);
            let bg = CreateSolidBrush(BORDER_CHROMA_KEY);
            let pen = CreatePen(PS_SOLID, 3, BORDER_CYAN_COLOR);
            let old_brush = SelectObject(hdc, HBRUSH(bg.0).into());
            let old_pen = SelectObject(hdc, pen.into());
            let _ = Rectangle(hdc, rc.left + 1, rc.top + 1, rc.right - 1, rc.bottom - 1);
            let _ = SelectObject(hdc, old_pen);
            let _ = SelectObject(hdc, old_brush);
            let _ = DeleteObject(pen.into());
            let _ = DeleteObject(bg.into());
            let _ = EndPaint(hwnd, &ps);
            LRESULT(0)
        }
        WM_CLOSE => {
            let _ = DestroyWindow(hwnd);
            LRESULT(0)
        }
        WM_DESTROY => {
            PostQuitMessage(0);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

struct ScrollCaptureApp {
    capture_rect: Rect,
    desktop_rect: Rect,
    hwnd: Option<HWND>,
    positioned: bool,
    reveal_frames: u8,

    direction: ScrollDirection,
    shared: Arc<Mutex<SharedScrollState>>,
    stop_flag: Arc<AtomicBool>,
    auto_scroll: Arc<AtomicBool>,
    auto_scroll_reset: Arc<AtomicBool>,
    undo_req: Arc<AtomicBool>,
    seam_adjust_req: Arc<AtomicI32>,
    trim_tail_req: Arc<AtomicU32>,
    worker: Option<JoinHandle<()>>,
    _border_guard: ScrollBorderGuard,

    prev_esc_down: bool,
    last_esc_at: Option<Instant>,
    preview_tex: Option<(u64, TextureHandle)>,
    outcome: Arc<Mutex<ScrollFinishAction>>,
}

/// Launches the side-docked live scrolling capture & preview window outside `capture_rect`.
pub fn run_scroll_capture_window(
    options: ScrollWindowOptions,
) -> anyhow::Result<ScrollFinishAction> {
    let win_w = 420.0_f32;
    let win_h = 580.0_f32;
    let desk = options.desktop_rect;
    let r = options.capture_rect;

    let (init_x, init_y) = compute_control_window_pos(r, desk, win_w as i32, win_h as i32);

    let outcome = Arc::new(Mutex::new(ScrollFinishAction::Cancelled));
    let outcome_clone = Arc::clone(&outcome);

    let stop_flag = Arc::new(AtomicBool::new(false));
    let auto_scroll = Arc::new(AtomicBool::new(options.auto_scroll_default));
    let auto_scroll_reset = Arc::new(AtomicBool::new(options.auto_scroll_default));
    let undo_req = Arc::new(AtomicBool::new(false));
    let seam_adjust_req = Arc::new(AtomicI32::new(0));
    let trim_tail_req = Arc::new(AtomicU32::new(0));

    let border_guard = ScrollBorderGuard::spawn(r);

    let shared = Arc::new(Mutex::new(SharedScrollState {
        preview_rgba: None,
        preview_rev: 0,
        total_width: r.width.max(1) as u32,
        total_height: r.height.max(1) as u32,
        frame_count: 0,
        last_added_rows: None,
        status: if options.auto_scroll_default {
            "自动滚屏中（移动鼠标 / 点击 / Esc 即停）".to_string()
        } else {
            "手动模式：请在目标窗口向下滚动鼠标滚轮".to_string()
        },
        final_image: None,
    }));

    let direction = options.initial_direction;
    let worker = spawn_scroll_worker(
        r,
        direction,
        Arc::clone(&shared),
        Arc::clone(&stop_flag),
        Arc::clone(&auto_scroll),
        Arc::clone(&auto_scroll_reset),
        Arc::clone(&undo_req),
        Arc::clone(&seam_adjust_req),
        Arc::clone(&trim_tail_req),
    );

    let viewport = egui::ViewportBuilder::default()
        .with_title("闪贴 · 长截图")
        .with_icon(crate::icons::app_icon_data())
        .with_visible(false)
        .with_always_on_top()
        .with_resizable(true)
        .with_min_inner_size([340.0, 420.0])
        .with_drag_and_drop(false)
        .with_position([init_x as f32, init_y as f32])
        .with_inner_size([win_w, win_h]);

    let native_options = eframe::NativeOptions {
        viewport,
        wgpu_options: crate::theme::low_memory_wgpu_options(),
        ..Default::default()
    };

    let mut holder = Some((
        r,
        desk,
        shared,
        stop_flag,
        auto_scroll,
        auto_scroll_reset,
        undo_req,
        seam_adjust_req,
        trim_tail_req,
        worker,
        border_guard,
    ));

    eframe::run_native(
        "闪贴 · 长截图",
        native_options,
        Box::new(move |cc| {
            install_cjk_fonts(&cc.egui_ctx);
            apply_polished_dark_theme(&cc.egui_ctx);
            let hwnd = cc.window_handle().ok().and_then(|wh| match wh.as_raw() {
                RawWindowHandle::Win32(h) => Some(HWND(h.hwnd.get() as *mut _)),
                _ => None,
            });
            if let Some(h) = hwnd {
                theme::apply_win11_light_chrome(h);
                theme::disable_window_transitions(h);
                theme::set_window_cloaked(h, true);
                unsafe {
                    let _ = SetWindowDisplayAffinity(h, WDA_EXCLUDEFROMCAPTURE);
                    let _ = ShowWindow(h, SW_SHOWNOACTIVATE);
                }
                cc.egui_ctx
                    .send_viewport_cmd(ViewportCommand::Visible(true));
            }
            let (
                capture_rect,
                desktop_rect,
                shared,
                stop_flag,
                auto_scroll,
                auto_scroll_reset,
                undo_req,
                seam_adjust_req,
                trim_tail_req,
                worker,
                border_guard,
            ) = holder.take().expect("scroll app creator runs once");
            Ok(Box::new(ScrollCaptureApp {
                capture_rect,
                desktop_rect,
                hwnd,
                positioned: false,
                reveal_frames: 0,
                direction: ScrollDirection::Vertical,
                shared,
                stop_flag,
                auto_scroll,
                auto_scroll_reset,
                undo_req,
                seam_adjust_req,
                trim_tail_req,
                worker: Some(worker),
                _border_guard: border_guard,
                prev_esc_down: true,
                last_esc_at: None,
                preview_tex: None,
                outcome: outcome_clone,
            }))
        }),
    )
    .map_err(|e| anyhow!("failed to run scroll capture window: {e}"))?;

    let final_act = outcome
        .lock()
        .map(|g| g.clone())
        .unwrap_or(ScrollFinishAction::Cancelled);
    Ok(final_act)
}

fn compute_control_window_pos(r: Rect, desk: Rect, phys_w: i32, phys_h: i32) -> (i32, i32) {
    let gap = 14_i32;
    let pos_x = if r.right() + gap + phys_w <= desk.right() {
        r.right() + gap
    } else if r.x - gap - phys_w >= desk.x {
        r.x - gap - phys_w
    } else {
        (desk.right() - phys_w - 12).max(desk.x + 8)
    };
    let pos_y =
        r.y.clamp(desk.y + 8, (desk.bottom() - phys_h - 12).max(desk.y + 8));
    (pos_x, pos_y)
}

fn key_is_down(vk: u16) -> bool {
    unsafe { (GetAsyncKeyState(vk as i32) as u16 & 0x8000) != 0 }
}

fn cursor_pos() -> Option<(i32, i32)> {
    let mut pt = POINT::default();
    unsafe { GetCursorPos(&mut pt).ok() }.map(|_| (pt.x, pt.y))
}

#[allow(clippy::too_many_arguments)]
fn spawn_scroll_worker(
    rect: Rect,
    direction: ScrollDirection,
    shared: Arc<Mutex<SharedScrollState>>,
    stop_flag: Arc<AtomicBool>,
    auto_scroll: Arc<AtomicBool>,
    auto_scroll_reset: Arc<AtomicBool>,
    undo_req: Arc<AtomicBool>,
    seam_adjust_req: Arc<AtomicI32>,
    trim_tail_req: Arc<AtomicU32>,
) -> JoinHandle<()> {
    thread::spawn(move || {
        let first = match capture_rect(rect, CaptureBackend::Gdi) {
            Ok(img) => img,
            Err(e) => {
                if let Ok(mut g) = shared.lock() {
                    g.status = format!("初始抓屏失败: {e}");
                }
                return;
            }
        };

        let mut stitcher = ScrollStitcher::with_direction(first, direction);
        publish_snapshot(&shared, &stitcher, None);

        let mut last_wheel_at = Instant::now();
        let mut last_capture_at = Instant::now();
        let mut consecutive_unchanged = 0usize;
        let mut auto_steps = 0usize;
        let mut anchor_cursor: Option<(i32, i32)> = None;

        while !stop_flag.load(Ordering::Acquire) {
            if undo_req.swap(false, Ordering::AcqRel) {
                if stitcher.undo_last_frame() {
                    publish_snapshot(&shared, &stitcher, Some("已撤销上一拼接帧".to_string()));
                } else if let Ok(mut g) = shared.lock() {
                    g.status = "已回到初始首帧，无法继续撤销".to_string();
                }
            }
            let seam_delta = seam_adjust_req.swap(0, Ordering::AcqRel);
            if seam_delta != 0 {
                if let Some((added, total)) = stitcher.adjust_last_seam(seam_delta) {
                    publish_snapshot(
                        &shared,
                        &stitcher,
                        Some(format!(
                            "已微调接缝 {seam_delta:+}px（末段 {added}px，总长 {total}px）"
                        )),
                    );
                }
            }
            let trim_rows = trim_tail_req.swap(0, Ordering::AcqRel);
            if trim_rows > 0 {
                let removed = stitcher.trim_tail_rows(trim_rows);
                if removed > 0 {
                    publish_snapshot(&shared, &stitcher, Some(format!("已裁剪末尾 {removed}px")));
                }
            }
            let is_auto = auto_scroll.load(Ordering::Acquire);
            if is_auto {
                if auto_scroll_reset.swap(false, Ordering::AcqRel) {
                    let cx = rect.x + rect.width / 2;
                    let cy = rect.y + rect.height / 2;
                    unsafe {
                        let _ = SetCursorPos(cx, cy);
                    }
                    anchor_cursor = cursor_pos().or(Some((cx, cy)));
                    auto_steps = 0;
                    consecutive_unchanged = 0;
                    last_wheel_at = Instant::now() - Duration::from_millis(300);
                }

                // Abort auto-scroll immediately on mouse movement, click, spacebar, or Esc.
                let mut cancel_reason: Option<&str> = None;
                if let (Some(anc), Some(cur)) = (anchor_cursor, cursor_pos()) {
                    if (cur.0 - anc.0).abs() > 16 || (cur.1 - anc.1).abs() > 16 {
                        cancel_reason = Some("检测到鼠标移动，已暂停自动滚屏");
                    }
                }
                if cancel_reason.is_none()
                    && (key_is_down(VK_LBUTTON.0)
                        || key_is_down(VK_RBUTTON.0)
                        || key_is_down(VK_SPACE.0))
                {
                    cancel_reason = Some("已暂停自动滚屏，可手动滚动或点击完成");
                }
                if cancel_reason.is_none() && key_is_down(VK_ESCAPE.0) {
                    cancel_reason = Some("已按 Esc 暂停自动滚屏（再按 Esc 取消退出）");
                }

                if let Some(msg) = cancel_reason {
                    auto_scroll.store(false, Ordering::Release);
                    anchor_cursor = None;
                    if let Ok(mut g) = shared.lock() {
                        g.status = msg.to_string();
                    }
                    thread::sleep(Duration::from_millis(40));
                    continue;
                }

                if last_wheel_at.elapsed() >= Duration::from_millis(360) {
                    match direction {
                        ScrollDirection::Vertical => send_scroll_wheel_down(),
                        ScrollDirection::Horizontal => send_scroll_wheel_right(),
                    }
                    last_wheel_at = Instant::now();
                    thread::sleep(Duration::from_millis(110));
                } else {
                    thread::sleep(Duration::from_millis(30));
                    continue;
                }
            } else {
                anchor_cursor = None;
                if last_capture_at.elapsed() < Duration::from_millis(110) {
                    thread::sleep(Duration::from_millis(30));
                    continue;
                }
            }

            if stop_flag.load(Ordering::Acquire) {
                break;
            }

            last_capture_at = Instant::now();
            let Ok(frame) = capture_rect(rect, CaptureBackend::Gdi) else {
                continue;
            };

            let outcome = stitcher.push_frame(frame);
            match outcome {
                StitchOutcome::Stitched { .. } => {
                    consecutive_unchanged = 0;
                    let note = if auto_scroll.load(Ordering::Acquire) {
                        auto_steps += 1;
                        if auto_steps >= MAX_AUTO_SCROLL_STEPS {
                            auto_scroll.store(false, Ordering::Release);
                            anchor_cursor = None;
                            format!("已自动拼接 {MAX_AUTO_SCROLL_STEPS} 步上限，可继续或点击完成")
                        } else {
                            format!("自动滚屏拼接中... ({auto_steps}/{MAX_AUTO_SCROLL_STEPS})")
                        }
                    } else {
                        "已拼接新内容（手动滚屏）".to_string()
                    };
                    publish_snapshot(&shared, &stitcher, Some(note));
                }
                StitchOutcome::Unchanged => {
                    if auto_scroll.load(Ordering::Acquire) {
                        consecutive_unchanged += 1;
                        if consecutive_unchanged >= 4 {
                            auto_scroll.store(false, Ordering::Release);
                            anchor_cursor = None;
                            if let Ok(mut g) = shared.lock() {
                                g.status = "页面暂无新变化，已停止自动滚屏".to_string();
                            }
                        }
                    }
                }
                StitchOutcome::MaxHeightReached => {
                    auto_scroll.store(false, Ordering::Release);
                    anchor_cursor = None;
                    if let Ok(mut g) = shared.lock() {
                        g.status = "已达到最大拼接高度 20,000 px".to_string();
                    }
                }
                StitchOutcome::NoMatch => {
                    if let Ok(mut g) = shared.lock() {
                        g.status = "滚动幅度过大或无重叠，请放慢速度或轻微回滚".to_string();
                    }
                }
            }
        }
    })
}

fn publish_snapshot(
    shared: &Arc<Mutex<SharedScrollState>>,
    stitcher: &ScrollStitcher,
    status_override: Option<String>,
) {
    let full = stitcher.current_image();
    let preview = downscale_for_preview(&full, 360);
    if let Ok(mut g) = shared.lock() {
        g.total_width = full.width;
        g.total_height = full.height;
        g.frame_count = stitcher.frame_count();
        g.last_added_rows = stitcher.last_added_rows();
        g.preview_rgba = Some(preview);
        g.preview_rev = g.preview_rev.wrapping_add(1);
        g.final_image = Some(full);
        if let Some(s) = status_override {
            g.status = s;
        }
    }
}

fn downscale_for_preview(img: &CapturedImage, max_w: u32) -> (usize, usize, Vec<u8>) {
    if img.width == 0 || img.height == 0 {
        return (1, 1, vec![0, 0, 0, 255]);
    }
    let scale_w = (max_w as f32 / img.width as f32).min(1.0);
    let scale_h = (4096.0 / img.height as f32).min(1.0);
    let scale = scale_w.min(scale_h);
    let pw = ((img.width as f32 * scale).round() as u32).max(1);
    let ph = ((img.height as f32 * scale).round() as u32).clamp(1, 4096);
    let mut rgba = Vec::with_capacity((pw * ph * 4) as usize);
    for py in 0..ph {
        let sy = ((py as f32 / ph as f32) * img.height as f32)
            .floor()
            .min((img.height - 1) as f32) as u32;
        for px in 0..pw {
            let sx = ((px as f32 / pw as f32) * img.width as f32)
                .floor()
                .min((img.width - 1) as f32) as u32;
            let idx = ((sy * img.width + sx) * 4) as usize;
            rgba.push(img.bgra[idx + 2]);
            rgba.push(img.bgra[idx + 1]);
            rgba.push(img.bgra[idx]);
            rgba.push(255);
        }
    }
    (pw as usize, ph as usize, rgba)
}

fn send_scroll_wheel_down() {
    unsafe {
        let input = INPUT {
            r#type: INPUT_MOUSE,
            Anonymous: INPUT_0 {
                mi: MOUSEINPUT {
                    dx: 0,
                    dy: 0,
                    mouseData: (-360_i32) as u32,
                    dwFlags: MOUSEEVENTF_WHEEL,
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        };
        let _ = SendInput(&[input], std::mem::size_of::<INPUT>() as i32);
    }
}

fn send_scroll_wheel_right() {
    unsafe {
        let input = INPUT {
            r#type: INPUT_MOUSE,
            Anonymous: INPUT_0 {
                mi: MOUSEINPUT {
                    dx: 0,
                    dy: 0,
                    mouseData: 360_i32 as u32,
                    dwFlags: MOUSEEVENTF_HWHEEL,
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        };
        let _ = SendInput(&[input], std::mem::size_of::<INPUT>() as i32);
    }
}

impl ScrollCaptureApp {
    fn switch_direction(&mut self, next_dir: ScrollDirection) {
        if self.direction == next_dir {
            return;
        }
        self.stop_flag.store(true, Ordering::Release);
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
        self.direction = next_dir;
        self.auto_scroll.store(false, Ordering::Release);
        self.stop_flag = Arc::new(AtomicBool::new(false));
        self.preview_tex = None;
        if let Ok(mut g) = self.shared.lock() {
            g.preview_rgba = None;
            g.final_image = None;
            g.frame_count = 0;
            g.last_added_rows = None;
            g.status = match next_dir {
                ScrollDirection::Vertical => "已切换为竖向长截图（手动或自动向下滚动）".into(),
                ScrollDirection::Horizontal => "已切换为横向长截图（手动或自动向右滚动）".into(),
            };
        }
        self.worker = Some(spawn_scroll_worker(
            self.capture_rect,
            self.direction,
            Arc::clone(&self.shared),
            Arc::clone(&self.stop_flag),
            Arc::clone(&self.auto_scroll),
            Arc::clone(&self.auto_scroll_reset),
            Arc::clone(&self.undo_req),
            Arc::clone(&self.seam_adjust_req),
            Arc::clone(&self.trim_tail_req),
        ));
    }
    fn take_final_image(&self) -> Option<CapturedImage> {
        self.stop_flag.store(true, Ordering::Release);
        self.shared
            .lock()
            .ok()
            .and_then(|mut g| g.final_image.take())
    }

    fn finish_with(&mut self, ctx: &egui::Context, action: ScrollFinishAction) {
        self.stop_flag.store(true, Ordering::Release);
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
        if let Ok(mut g) = self.outcome.lock() {
            *g = action;
        }
        ctx.send_viewport_cmd(ViewportCommand::Close);
    }
}

impl Drop for ScrollCaptureApp {
    fn drop(&mut self) {
        self.stop_flag.store(true, Ordering::Release);
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

impl eframe::App for ScrollCaptureApp {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        ctx.request_repaint_after(Duration::from_millis(80));

        if !self.positioned {
            self.positioned = true;
            let ppp = ctx.pixels_per_point().max(1.0);
            let phys_w = (380.0 * ppp).round() as i32;
            let phys_h = (580.0 * ppp).round() as i32;
            let (px, py) =
                compute_control_window_pos(self.capture_rect, self.desktop_rect, phys_w, phys_h);
            if let Some(hwnd) = self.hwnd {
                unsafe {
                    let _ = SetWindowDisplayAffinity(hwnd, WDA_EXCLUDEFROMCAPTURE);
                    let _ = SetWindowPos(
                        hwnd,
                        Some(HWND_TOPMOST),
                        px,
                        py,
                        phys_w,
                        phys_h,
                        SWP_SHOWWINDOW | SWP_NOACTIVATE,
                    );
                }
            }
        }

        if self.reveal_frames == 0 {
            self.reveal_frames = 1;
            ctx.request_repaint();
        } else if self.reveal_frames == 1 {
            self.reveal_frames = 2;
            if let Some(hwnd) = self.hwnd {
                theme::set_window_cloaked(hwnd, false);
            }
        }

        let esc_now = key_is_down(VK_ESCAPE.0);
        let global_esc = esc_now && !self.prev_esc_down;
        self.prev_esc_down = esc_now;

        let (egui_esc, enter, key_p, key_s, ctrl) = ctx.input(|i| {
            (
                i.key_pressed(Key::Escape),
                i.key_pressed(Key::Enter),
                i.key_pressed(Key::P),
                i.key_pressed(Key::S),
                i.modifiers.ctrl,
            )
        });

        let esc_debounced = (global_esc || (!esc_now && egui_esc))
            && self
                .last_esc_at
                .is_none_or(|t| t.elapsed() >= Duration::from_millis(220));
        if esc_debounced {
            self.last_esc_at = Some(Instant::now());
            if self.auto_scroll.swap(false, Ordering::AcqRel) {
                if let Ok(mut g) = self.shared.lock() {
                    g.status = "已按 Esc 暂停自动滚屏（再按 Esc 取消退出）".to_string();
                }
            } else {
                self.finish_with(&ctx, ScrollFinishAction::Cancelled);
                return;
            }
        }

        if enter {
            if let Some(img) = self.take_final_image() {
                self.finish_with(&ctx, ScrollFinishAction::CopyImage(img));
                return;
            }
        }
        if key_p && !ctrl {
            if let Some(img) = self.take_final_image() {
                self.finish_with(
                    &ctx,
                    ScrollFinishAction::PinImage {
                        image: img,
                        screen_rect: self.capture_rect,
                    },
                );
                return;
            }
        }
        if ctrl && key_s {
            if let Some(img) = self.take_final_image() {
                self.finish_with(&ctx, ScrollFinishAction::SaveImage(img));
                return;
            }
        }

        let (total_w, total_h, frames, last_added_rows, status, maybe_new_preview) = {
            if let Ok(g) = self.shared.lock() {
                let need_upload = self
                    .preview_tex
                    .as_ref()
                    .is_none_or(|(rev, _)| *rev != g.preview_rev);
                let prev = if need_upload {
                    g.preview_rgba.clone().map(|p| (g.preview_rev, p))
                } else {
                    None
                };
                (
                    g.total_width,
                    g.total_height,
                    g.frame_count,
                    g.last_added_rows,
                    g.status.clone(),
                    prev,
                )
            } else {
                (0, 0, 0, None, String::new(), None)
            }
        };

        if let Some((rev, (pw, ph, rgba))) = maybe_new_preview {
            let color_img = ColorImage::from_rgba_unmultiplied([pw, ph], &rgba);
            let tex = ctx.load_texture("scroll_preview", color_img, TextureOptions::LINEAR);
            self.preview_tex = Some((rev, tex));
        }

        let mut pending_action: Option<ScrollFinishAction> = None;

        egui::Panel::top("scroll_header")
            .resizable(false)
            .show_separator_line(false)
            .frame(
                egui::Frame::NONE
                    .fill(theme::SURFACE_CARD)
                    .inner_margin(Margin::symmetric(14, 12)),
            )
            .show(ui, |ui| {
                theme::draw_seam_bottom(ui);
                ui.horizontal(|ui| {
                    ui.label(theme::semibold("长截图实时拼接", 15.0, theme::TEXT_PRIMARY));
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        theme::status_pill(
                            ui,
                            &format!("{total_w}×{total_h} · {frames}帧"),
                            theme::ACCENT,
                            theme::ACCENT_SOFT,
                        );
                    });
                });
                ui.add_space(2.0);
                ui.label(
                    RichText::new(&status)
                        .size(11.5)
                        .color(theme::TEXT_SECONDARY),
                );
                ui.add_space(6.0);
                let is_auto = self.auto_scroll.load(Ordering::Acquire);
                let mut switch_dir_req: Option<ScrollDirection> = None;
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 5.0;
                    if theme::segmented_chip(ui, "手动", !is_auto, true).clicked() && is_auto {
                        self.auto_scroll.store(false, Ordering::Release);
                        if let Ok(mut g) = self.shared.lock() {
                            g.status = "已切换为手动滚屏（请滚动鼠标滚轮）".to_string();
                        }
                    }
                    if theme::segmented_chip(ui, "自动", is_auto, true).clicked() && !is_auto {
                        self.auto_scroll_reset.store(true, Ordering::Release);
                        self.auto_scroll.store(true, Ordering::Release);
                        if let Ok(mut g) = self.shared.lock() {
                            g.status = "自动滚屏中（移动鼠标 / 点击 / Esc 即停）".to_string();
                        }
                    }
                    theme::vertical_divider(ui, 16.0);
                    if theme::segmented_chip(
                        ui,
                        "竖向",
                        self.direction == ScrollDirection::Vertical,
                        true,
                    )
                    .clicked()
                    {
                        switch_dir_req = Some(ScrollDirection::Vertical);
                    }
                    if theme::segmented_chip(
                        ui,
                        "横向",
                        self.direction == ScrollDirection::Horizontal,
                        true,
                    )
                    .clicked()
                    {
                        switch_dir_req = Some(ScrollDirection::Horizontal);
                    }
                    if action_pill_button(ui, IconKind::UndoStep, "撤销", false, frames > 1)
                        .clicked()
                    {
                        self.undo_req.store(true, Ordering::Release);
                    }
                });
                if let Some(dir) = switch_dir_req {
                    self.switch_direction(dir);
                }
                if frames > 1 {
                    ui.add_space(5.0);
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 4.0;
                        let seam_lbl = match last_added_rows {
                            Some(n) => format!("接缝({n}px):"),
                            None => "接缝:".to_string(),
                        };
                        ui.label(
                            RichText::new(seam_lbl)
                                .size(11.0)
                                .color(theme::TEXT_SECONDARY),
                        );
                        if theme::segmented_chip(ui, "-8", false, true)
                            .on_hover_text("将上一拼接段末尾回缩 8 px")
                            .clicked()
                        {
                            self.seam_adjust_req.fetch_add(-8, Ordering::AcqRel);
                        }
                        if theme::segmented_chip(ui, "-2", false, true)
                            .on_hover_text("将上一拼接段末尾回缩 2 px")
                            .clicked()
                        {
                            self.seam_adjust_req.fetch_add(-2, Ordering::AcqRel);
                        }
                        if theme::segmented_chip(ui, "+2", false, true)
                            .on_hover_text("将上一拼接段末尾扩展 2 px")
                            .clicked()
                        {
                            self.seam_adjust_req.fetch_add(2, Ordering::AcqRel);
                        }
                        if theme::segmented_chip(ui, "+8", false, true)
                            .on_hover_text("将上一拼接段末尾扩展 8 px")
                            .clicked()
                        {
                            self.seam_adjust_req.fetch_add(8, Ordering::AcqRel);
                        }
                        theme::vertical_divider(ui, 14.0);
                        if theme::segmented_chip(ui, "裁底16", false, true)
                            .on_hover_text("直接裁剪当前长图末尾 16 px（去除底部漂浮干扰）")
                            .clicked()
                        {
                            self.trim_tail_req.fetch_add(16, Ordering::AcqRel);
                        }
                    });
                }
            });

        egui::Panel::bottom("scroll_footer")
            .resizable(false)
            .show_separator_line(false)
            .frame(
                egui::Frame::NONE
                    .fill(theme::SURFACE_CARD)
                    .inner_margin(Margin::symmetric(12, 10)),
            )
            .show(ui, |ui| {
                theme::draw_seam_top(ui);
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 6.0;
                    if action_pill_button(ui, IconKind::Copy, "完成复制", true, true).clicked()
                    {
                        if let Some(img) = self.take_final_image() {
                            pending_action = Some(ScrollFinishAction::CopyImage(img));
                        }
                    }
                    if action_pill_button(ui, IconKind::Pin, "贴图", false, true).clicked() {
                        if let Some(img) = self.take_final_image() {
                            pending_action = Some(ScrollFinishAction::PinImage {
                                image: img,
                                screen_rect: self.capture_rect,
                            });
                        }
                    }
                    if action_pill_button(ui, IconKind::Ocr, "贴图+OCR", false, true).clicked() {
                        if let Some(img) = self.take_final_image() {
                            pending_action = Some(ScrollFinishAction::PinAndOcr {
                                image: img,
                                screen_rect: self.capture_rect,
                            });
                        }
                    }
                    if action_pill_button(ui, IconKind::Save, "保存", false, true).clicked() {
                        if let Some(img) = self.take_final_image() {
                            pending_action = Some(ScrollFinishAction::SaveImage(img));
                        }
                    }
                    if theme::styled_button(ui, "取消", ButtonTone::Secondary, true).clicked() {
                        pending_action = Some(ScrollFinishAction::Cancelled);
                    }
                });
            });

        egui::CentralPanel::default()
            .frame(
                egui::Frame::NONE
                    .fill(theme::BG_CANVAS)
                    .inner_margin(Margin::same(10)),
            )
            .show(ui, |ui| {
                theme::compact_card_frame().show(ui, |ui| {
                    egui::ScrollArea::vertical()
                        .auto_shrink([false, false])
                        .stick_to_bottom(true)
                        .show(ui, |ui| {
                            if let Some((_, tex)) = &self.preview_tex {
                                let tex_sz = tex.resolution_vec2();
                                let avail_w = (ui.available_width() - 6.0).max(160.0);
                                let fit_w = avail_w;
                                let fit_h = (tex_sz.y * (fit_w / tex_sz.x.max(1.0))).max(24.0);
                                ui.image(egui::load::SizedTexture::new(
                                    tex.id(),
                                    Vec2::new(fit_w, fit_h),
                                ));
                            } else {
                                ui.centered_and_justified(|ui| {
                                    ui.label(
                                        RichText::new("等待首帧画面...")
                                            .size(13.0)
                                            .color(theme::TEXT_MUTED),
                                    );
                                });
                            }
                        });
                });
            });

        if let Some(act) = pending_action {
            self.finish_with(&ctx, act);
        }
    }
}
