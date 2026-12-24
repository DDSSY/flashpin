use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU16, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use anyhow::anyhow;
use capture::{
    capture_rect, composite_system_cursor, draw_click_ripple, draw_keystroke_hud,
    enumerate_monitors, mp4_target_dimensions, start_monitor_stream_nv12, AudioCaptureConfig,
    AudioMixerCapture, CaptureBackend, GifRecorder, Mp4AudioOptions, Mp4Recorder, Point, Rect,
    StreamFramePayload, WgcStreamSession, AUDIO_SAMPLE_RATE,
};
use eframe::egui;
use egui::{CornerRadius, Key, Margin, RichText, Sense, Stroke, Vec2, ViewportCommand};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{
    CloseHandle, COLORREF, HANDLE, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM,
};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, CreatePen, CreateSolidBrush, DeleteObject, EndPaint, Rectangle, SelectObject,
    HBRUSH, PAINTSTRUCT, PS_SOLID,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::{
    CreateWaitableTimerExW, SetWaitableTimer, WaitForSingleObject,
    CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, INFINITE,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, VK_BACK, VK_CONTROL, VK_DELETE, VK_DOWN, VK_ESCAPE, VK_LBUTTON, VK_LEFT,
    VK_LWIN, VK_MENU, VK_RBUTTON, VK_RETURN, VK_RIGHT, VK_RWIN, VK_SHIFT, VK_SPACE, VK_TAB, VK_UP,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetClientRect, GetCursorPos,
    GetMessageW, PostMessageW, PostQuitMessage, RegisterClassW, SetLayeredWindowAttributes,
    SetWindowDisplayAffinity, SetWindowPos, ShowWindow, TranslateMessage, HWND_TOPMOST,
    LWA_COLORKEY, MSG, SWP_NOACTIVATE, SWP_SHOWWINDOW, SW_SHOWNOACTIVATE, WDA_EXCLUDEFROMCAPTURE,
    WM_CLOSE, WM_DESTROY, WM_ERASEBKGND, WM_PAINT, WNDCLASSW, WS_EX_LAYERED, WS_EX_NOACTIVATE,
    WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_EX_TRANSPARENT, WS_POPUP, WS_VISIBLE,
};

use crate::icons::{
    action_pill_button_toned, apply_polished_dark_theme, tool_icon_button_toned, IconButtonTone,
    IconKind,
};
use crate::overlay::install_cjk_fonts;
use crate::theme;

const REC_CHROMA_KEY: COLORREF = COLORREF(0x00FF_00FF);
const REC_BORDER_RED: COLORREF = COLORREF(0x0044_44EF); // RGB(239, 68, 68) in BGR

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum RecordFormat {
    #[default]
    Gif,
    Mp4,
}

#[derive(Debug, Clone)]
pub enum RecordFinishAction {
    Saved { path: PathBuf, frames: usize },
    Cancelled,
}

pub type PickSavePathFn = Arc<dyn Fn(&std::path::Path) -> Option<PathBuf> + Send + Sync>;

pub struct RecordWindowOptions {
    pub capture_rect: Rect,
    pub desktop_rect: Rect,
    pub save_path: PathBuf,
    pub format: RecordFormat,
    pub initial_fps: u16,
    pub include_cursor: bool,
    pub highlight_clicks: bool,
    pub record_system_audio: bool,
    pub record_microphone: bool,
    pub on_pick_save_path: Option<PickSavePathFn>,
    pub on_pick_mp4_path: Option<PickSavePathFn>,
}

struct SharedRecordState {
    frames: usize,
    current_fps: f32,
    gpu_nv12_active: bool,
    elapsed_ms: u64,
    status: String,
    result_frames: Option<usize>,
    error: Option<String>,
}

struct RecordBorderGuard {
    hwnd_raw: isize,
    thread: Option<JoinHandle<()>>,
}

impl RecordBorderGuard {
    fn spawn(capture_rect: Rect) -> Self {
        let (tx, rx) = mpsc::channel::<isize>();
        let thread = thread::spawn(move || {
            run_rec_border_loop(capture_rect, tx);
        });
        let hwnd_raw = rx.recv_timeout(Duration::from_millis(600)).unwrap_or(0);
        Self {
            hwnd_raw,
            thread: Some(thread),
        }
    }
}

impl Drop for RecordBorderGuard {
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

fn run_rec_border_loop(capture_rect: Rect, ready_tx: mpsc::Sender<isize>) {
    unsafe {
        let Ok(hmod) = GetModuleHandleW(None) else {
            let _ = ready_tx.send(0);
            return;
        };
        let class_name = w!("FlashPinRecordBorderClass");
        let wc = WNDCLASSW {
            lpfnWndProc: Some(rec_border_wnd_proc),
            hInstance: hmod.into(),
            hbrBackground: CreateSolidBrush(REC_CHROMA_KEY),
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

        let _ = SetLayeredWindowAttributes(hwnd, REC_CHROMA_KEY, 255, LWA_COLORKEY);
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

unsafe extern "system" fn rec_border_wnd_proc(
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
            let bg = CreateSolidBrush(REC_CHROMA_KEY);
            let pen = CreatePen(PS_SOLID, 3, REC_BORDER_RED);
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

struct RecordWindowApp {
    capture_rect: Rect,
    desktop_rect: Rect,
    save_path: PathBuf,
    format: RecordFormat,
    include_cursor: bool,
    hwnd: Option<HWND>,
    positioned: bool,
    reveal_frames: u8,

    shared: Arc<Mutex<SharedRecordState>>,
    stop_flag: Arc<AtomicBool>,
    paused_flag: Arc<AtomicBool>,
    fps_target: Arc<AtomicU16>,
    highlight_clicks_flag: Arc<AtomicBool>,
    show_keystrokes_flag: Arc<AtomicBool>,
    system_audio_flag: Arc<AtomicBool>,
    microphone_flag: Arc<AtomicBool>,
    audio_stream_opened: bool,
    countdown_ends_at: Option<Instant>,
    worker: Option<JoinHandle<()>>,
    _border_guard: RecordBorderGuard,
    on_pick_save_path: Option<PickSavePathFn>,
    on_pick_mp4_path: Option<PickSavePathFn>,

    prev_esc_down: bool,
    outcome: Arc<Mutex<RecordFinishAction>>,
}

/// Launches the compact always-on-top GIF/MP4 screen recording controller outside `capture_rect`.
pub fn run_record_window(options: RecordWindowOptions) -> anyhow::Result<RecordFinishAction> {
    let win_w = if options.format == RecordFormat::Mp4 {
        732.0_f32
    } else {
        620.0_f32
    };
    let win_h = 52.0_f32;
    let desk = options.desktop_rect;
    let r = options.capture_rect;

    let (init_x, init_y) = compute_rec_pos(r, desk, win_w as i32, win_h as i32);

    let outcome = Arc::new(Mutex::new(RecordFinishAction::Cancelled));
    let outcome_clone = Arc::clone(&outcome);

    let stop_flag = Arc::new(AtomicBool::new(false));
    let paused_flag = Arc::new(AtomicBool::new(false));
    let fps_target = Arc::new(AtomicU16::new(options.initial_fps.clamp(5, 30)));
    let highlight_clicks_flag = Arc::new(AtomicBool::new(options.highlight_clicks));
    let show_keystrokes_flag = Arc::new(AtomicBool::new(false));
    let system_audio_flag = Arc::new(AtomicBool::new(options.record_system_audio));
    let microphone_flag = Arc::new(AtomicBool::new(options.record_microphone));
    let audio_stream_opened = options.format == RecordFormat::Mp4
        && (options.record_system_audio || options.record_microphone);
    let border_guard = RecordBorderGuard::spawn(r);

    let save_path = match options.format {
        RecordFormat::Gif => options.save_path.with_extension("gif"),
        RecordFormat::Mp4 => options.save_path.with_extension("mp4"),
    };
    let status_lbl = match options.format {
        RecordFormat::Gif => "正在录制 GIF...".to_string(),
        RecordFormat::Mp4 => "正在录制 MP4 (H.264)...".to_string(),
    };

    let shared = Arc::new(Mutex::new(SharedRecordState {
        frames: 0,
        current_fps: 0.0,
        gpu_nv12_active: false,
        elapsed_ms: 0,
        status: status_lbl,
        result_frames: None,
        error: None,
    }));

    let worker = spawn_record_worker(
        r,
        save_path.clone(),
        options.format,
        options.include_cursor,
        Arc::clone(&highlight_clicks_flag),
        Arc::clone(&show_keystrokes_flag),
        Arc::clone(&system_audio_flag),
        Arc::clone(&microphone_flag),
        audio_stream_opened,
        Arc::clone(&shared),
        Arc::clone(&stop_flag),
        Arc::clone(&paused_flag),
        Arc::clone(&fps_target),
    );

    let viewport = egui::ViewportBuilder::default()
        .with_title("闪贴 · 区域录屏")
        .with_icon(crate::icons::app_icon_data())
        .with_visible(false)
        .with_decorations(false)
        .with_always_on_top()
        .with_resizable(false)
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
        save_path,
        options.format,
        options.include_cursor,
        shared,
        stop_flag,
        paused_flag,
        fps_target,
        highlight_clicks_flag,
        show_keystrokes_flag,
        system_audio_flag,
        microphone_flag,
        audio_stream_opened,
        worker,
        border_guard,
        options.on_pick_save_path,
        options.on_pick_mp4_path,
    ));

    eframe::run_native(
        "闪贴 · 区域录屏",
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
                save_path,
                format,
                include_cursor,
                shared,
                stop_flag,
                paused_flag,
                fps_target,
                highlight_clicks_flag,
                show_keystrokes_flag,
                system_audio_flag,
                microphone_flag,
                audio_stream_opened,
                worker,
                border_guard,
                on_pick_save_path,
                on_pick_mp4_path,
            ) = holder.take().expect("record creator runs once");
            Ok(Box::new(RecordWindowApp {
                capture_rect,
                desktop_rect,
                save_path,
                format,
                include_cursor,
                hwnd,
                positioned: false,
                reveal_frames: 0,
                shared,
                stop_flag,
                paused_flag,
                fps_target,
                highlight_clicks_flag,
                show_keystrokes_flag,
                system_audio_flag,
                microphone_flag,
                audio_stream_opened,
                countdown_ends_at: None,
                worker: Some(worker),
                _border_guard: border_guard,
                on_pick_save_path,
                on_pick_mp4_path,
                prev_esc_down: true,
                outcome: outcome_clone,
            }))
        }),
    )
    .map_err(|e| anyhow!("failed to run record window: {e}"))?;

    let final_act = outcome
        .lock()
        .map(|g| g.clone())
        .unwrap_or(RecordFinishAction::Cancelled);
    Ok(final_act)
}

fn compute_rec_pos(r: Rect, desk: Rect, phys_w: i32, phys_h: i32) -> (i32, i32) {
    let gap = 10_i32;
    let x =
        r.x.clamp(desk.x + 8, (desk.right() - phys_w - 8).max(desk.x + 8));
    let y = if r.bottom() + gap + phys_h <= desk.bottom() {
        r.bottom() + gap
    } else if r.y - gap - phys_h >= desk.y {
        r.y - gap - phys_h
    } else {
        (desk.bottom() - phys_h - 12).max(desk.y + 8)
    };
    (x, y)
}

enum RecorderSink {
    Gif(GifRecorder),
    Mp4(Mp4Recorder),
}

impl RecorderSink {
    fn push_payload(
        &mut self,
        payload: &StreamFramePayload,
        fallback_frame_ms: u16,
        elapsed: Duration,
    ) -> capture::Result<bool> {
        match (self, payload) {
            (Self::Gif(g), StreamFramePayload::Bgra(img)) => {
                g.push_frame_at(img, elapsed, fallback_frame_ms)?;
                Ok(false)
            }
            (Self::Mp4(m), StreamFramePayload::Bgra(img)) => {
                m.push_frame(img, elapsed)?;
                Ok(false)
            }
            (Self::Mp4(m), StreamFramePayload::Nv12(nv12)) => {
                m.push_nv12_frame(&nv12.data, nv12.width, nv12.height, elapsed)?;
                Ok(true)
            }
            (Self::Gif(_), StreamFramePayload::Nv12(_)) => Ok(false),
        }
    }

    fn frame_count(&self) -> usize {
        match self {
            Self::Gif(g) => g.frame_count(),
            Self::Mp4(m) => m.frame_count(),
        }
    }

    fn finish(self) -> capture::Result<usize> {
        match self {
            Self::Gif(g) => g.finish(),
            Self::Mp4(m) => m.finish(),
        }
    }
}

struct ActiveWallClock {
    accumulated: Duration,
    segment_start: Option<Instant>,
}

impl ActiveWallClock {
    fn new(initially_paused: bool) -> Self {
        Self {
            accumulated: Duration::ZERO,
            segment_start: (!initially_paused).then(Instant::now),
        }
    }

    fn sync_paused(&mut self, paused: bool) {
        if paused {
            if let Some(start) = self.segment_start.take() {
                self.accumulated += start.elapsed();
            }
        } else if self.segment_start.is_none() {
            self.segment_start = Some(Instant::now());
        }
    }

    fn elapsed(&self) -> Duration {
        self.accumulated + self.segment_start.map_or(Duration::ZERO, |s| s.elapsed())
    }
}

struct HighResSleepTimer(Option<HANDLE>);

impl HighResSleepTimer {
    fn new() -> Self {
        let handle = unsafe {
            CreateWaitableTimerExW(
                None,
                PCWSTR::null(),
                CREATE_WAITABLE_TIMER_HIGH_RESOLUTION,
                0x001F_0003,
            )
            .ok()
        };
        Self(handle)
    }

    fn sleep_for(&self, d: Duration) {
        if d.is_zero() {
            return;
        }
        if let Some(h) = self.0 {
            let due_100ns = -((d.as_nanos() / 100).max(1) as i64);
            let armed = unsafe { SetWaitableTimer(h, &due_100ns, 0, None, None, false).is_ok() };
            if armed {
                unsafe {
                    let _ = WaitForSingleObject(h, INFINITE);
                }
                return;
            }
        }
        thread::sleep(d);
    }
}

impl Drop for HighResSleepTimer {
    fn drop(&mut self) {
        if let Some(h) = self.0.take() {
            unsafe {
                let _ = CloseHandle(h);
            }
        }
    }
}

enum EncodeMsg {
    Frame {
        payload: StreamFramePayload,
        elapsed: Duration,
        fallback_ms: u16,
    },
    Finish {
        final_elapsed: Duration,
    },
}

#[allow(clippy::too_many_arguments)]
fn spawn_record_worker(
    rect: Rect,
    save_path: PathBuf,
    format: RecordFormat,
    include_cursor: bool,
    highlight_clicks: Arc<AtomicBool>,
    show_keystrokes: Arc<AtomicBool>,
    system_audio: Arc<AtomicBool>,
    microphone: Arc<AtomicBool>,
    open_audio_stream: bool,
    shared: Arc<Mutex<SharedRecordState>>,
    stop_flag: Arc<AtomicBool>,
    paused_flag: Arc<AtomicBool>,
    fps_target: Arc<AtomicU16>,
) -> JoinHandle<()> {
    thread::spawn(move || {
        let init_fps = fps_target.load(Ordering::Acquire).clamp(5, 30);
        let audio_capture = (format == RecordFormat::Mp4 && open_audio_stream).then(|| {
            let cap = AudioMixerCapture::start(
                AudioCaptureConfig {
                    system_audio: system_audio.load(Ordering::Acquire),
                    microphone: microphone.load(Ordering::Acquire),
                },
                Arc::clone(&paused_flag),
                Arc::clone(&system_audio),
                Arc::clone(&microphone),
            );
            let msg = cap.status_message();
            if let Ok(mut g) = shared.lock() {
                g.status = format!("正在录制 MP4 (H.264) · {msg}");
            }
            Arc::new(cap)
        });

        let enc_w = rect.width as u32;
        let enc_h = rect.height as u32;
        let nv12_target =
            (format == RecordFormat::Mp4).then(|| mp4_target_dimensions(enc_w, enc_h, 1920));
        let initial_wants_nv12 = format == RecordFormat::Mp4
            && !include_cursor
            && !highlight_clicks.load(Ordering::Acquire)
            && !show_keystrokes.load(Ordering::Acquire);

        let wgc_stream: Option<WgcStreamSession> = enumerate_monitors()
            .ok()
            .and_then(|mons| mons.into_iter().find(|m| m.rect.contains_rect(rect)))
            .and_then(|mon| {
                let hdr_nits = mon.hdr_enabled.then_some(mon.sdr_white_nits.max(80) as f32);
                start_monitor_stream_nv12(
                    mon.hmonitor_raw,
                    mon.rect,
                    rect,
                    hdr_nits,
                    nv12_target,
                    initial_wants_nv12,
                )
                .ok()
            });

        // Dedicated bounded encoder thread owns `IMFSinkWriter` (`!Send`) on one thread and keeps
        // MF/GIF encoding latency from throttling screen capture.
        let (enc_tx, enc_rx) = mpsc::sync_channel::<EncodeMsg>(4);
        let (init_tx, init_rx) = mpsc::sync_channel::<bool>(1);
        let shared_enc = Arc::clone(&shared);
        let audio_enc = audio_capture.clone();
        let save_path_enc = save_path.clone();
        let enc_thread = thread::Builder::new()
            .name("flashpin-rec-enc".into())
            .spawn(move || {
                let mut rec = match format {
                    RecordFormat::Gif => match GifRecorder::new(&save_path_enc, 1600) {
                        Ok(g) => RecorderSink::Gif(g),
                        Err(e) => {
                            if let Ok(mut g) = shared_enc.lock() {
                                g.error = Some(format!("初始化 GIF 编码器失败: {e}"));
                            }
                            let _ = init_tx.send(false);
                            return;
                        }
                    },
                    RecordFormat::Mp4 => {
                        let aopts = audio_enc.as_ref().map(|_| Mp4AudioOptions::default());
                        match Mp4Recorder::create_with_audio(
                            &save_path_enc,
                            enc_w,
                            enc_h,
                            init_fps,
                            1920,
                            aopts,
                        ) {
                            Ok(m) => RecorderSink::Mp4(m),
                            Err(e) => {
                                if let Ok(mut g) = shared_enc.lock() {
                                    g.error = Some(format!("初始化 MP4 编码器失败: {e}"));
                                }
                                let _ = init_tx.send(false);
                                return;
                            }
                        }
                    }
                };

                // Discard pre-roll audio accumulated while initializing MF/WGC so audio aligns with frame 0.
                if let Some(ref ac) = audio_enc {
                    let _ = ac.take_mixed_pcm_i16(AUDIO_SAMPLE_RATE as usize);
                }
                let _ = init_tx.send(true);

                let mut pushed_audio_samples = 0_u64;
                let mut flush_audio_until = |mp4: &mut Mp4Recorder, target_elapsed: Duration| {
                    if let Some(ref ac) = audio_enc {
                        if mp4.has_audio_stream() {
                            let target_samples =
                                ((target_elapsed.as_micros() * AUDIO_SAMPLE_RATE as u128)
                                    / 1_000_000) as u64;
                            let need = target_samples.saturating_sub(pushed_audio_samples);
                            if need > 0 {
                                let pcm = ac.take_mixed_pcm_i16(need as usize);
                                if mp4.push_audio_pcm(&pcm).is_ok() {
                                    pushed_audio_samples += need;
                                }
                            }
                        }
                    }
                };

                let mut fps_win_start = Instant::now();
                let mut fps_win_frames = 0usize;
                let mut ema_fps = 0.0_f32;

                while let Ok(msg) = enc_rx.recv() {
                    match msg {
                        EncodeMsg::Frame {
                            payload,
                            elapsed,
                            fallback_ms,
                        } => {
                            if let Ok(used_gpu_nv12) =
                                rec.push_payload(&payload, fallback_ms, elapsed)
                            {
                                if let RecorderSink::Mp4(mp4) = &mut rec {
                                    flush_audio_until(mp4, elapsed);
                                }
                                fps_win_frames += 1;
                                let win_dt = fps_win_start.elapsed().as_secs_f32();
                                if win_dt >= 0.45 {
                                    let inst_fps = fps_win_frames as f32 / win_dt.max(0.001);
                                    ema_fps = if ema_fps <= 0.0 {
                                        inst_fps
                                    } else {
                                        ema_fps * 0.6 + inst_fps * 0.4
                                    };
                                    fps_win_start = Instant::now();
                                    fps_win_frames = 0;
                                }
                                if let Ok(mut g) = shared_enc.lock() {
                                    g.frames = rec.frame_count();
                                    g.current_fps = ema_fps;
                                    g.gpu_nv12_active = used_gpu_nv12;
                                }
                            }
                        }
                        EncodeMsg::Finish { final_elapsed } => {
                            if let RecorderSink::Mp4(mp4) = &mut rec {
                                flush_audio_until(mp4, final_elapsed);
                            }
                            break;
                        }
                    }
                }

                match rec.finish() {
                    Ok(frames) => {
                        if let Ok(mut g) = shared_enc.lock() {
                            g.result_frames = Some(frames);
                        }
                    }
                    Err(e) => {
                        if let Ok(mut g) = shared_enc.lock() {
                            g.error = Some(format!("写入录屏文件失败: {e}"));
                        }
                    }
                }
            })
            .expect("spawn recording encoder thread");

        if !matches!(init_rx.recv(), Ok(true)) {
            if let Some(s) = wgc_stream {
                s.stop();
            }
            let _ = enc_thread.join();
            return;
        }

        let sleep_timer = HighResSleepTimer::new();
        let mut clock = ActiveWallClock::new(paused_flag.load(Ordering::Acquire));
        let mut next_deadline = Instant::now();
        let mut prev_lbutton = false;
        let mut prev_rbutton = false;
        let mut ripples: Vec<(Instant, Point, bool)> = Vec::new();
        let mut prev_pressed_vks: Vec<i32> = Vec::new();
        let mut last_keystroke: Option<(String, Instant)> = None;
        let mut last_sent_seq: u64 = 0;
        let mut last_sent_at: Option<Instant> = None;
        let origin = Point::new(rect.x, rect.y);

        while !stop_flag.load(Ordering::Acquire) {
            let fps = fps_target.load(Ordering::Acquire).clamp(5, 30) as u64;
            let frame_step = Duration::from_nanos(1_000_000_000 / fps);
            let fallback_ms = (1000 / fps).max(20) as u16;
            let paused = paused_flag.load(Ordering::Acquire);
            clock.sync_paused(paused);

            if highlight_clicks.load(Ordering::Acquire) {
                let (l_down, r_down, pt) = unsafe {
                    let ld = (GetAsyncKeyState(VK_LBUTTON.0 as i32) as u16 & 0x8000) != 0;
                    let rd = (GetAsyncKeyState(VK_RBUTTON.0 as i32) as u16 & 0x8000) != 0;
                    let mut p = POINT::default();
                    let _ = GetCursorPos(&mut p);
                    (ld, rd, Point::new(p.x, p.y))
                };
                if l_down && !prev_lbutton {
                    ripples.push((Instant::now(), pt, false));
                }
                if r_down && !prev_rbutton {
                    ripples.push((Instant::now(), pt, true));
                }
                prev_lbutton = l_down;
                prev_rbutton = r_down;
                ripples.retain(|(t, _, _)| t.elapsed() <= Duration::from_millis(360));
            } else {
                ripples.clear();
            }

            if show_keystrokes.load(Ordering::Acquire) {
                if let Some(chord) = poll_active_keystroke_label(&mut prev_pressed_vks) {
                    last_keystroke = Some((chord, Instant::now()));
                }
            } else {
                prev_pressed_vks.clear();
                last_keystroke = None;
            }

            if !paused {
                let needs_overlay =
                    include_cursor || !ripples.is_empty() || last_keystroke.is_some();
                if let Some(ref s) = wgc_stream {
                    s.set_prefer_gpu_nv12(format == RecordFormat::Mp4 && !needs_overlay);
                }
                let wgc_hit = wgc_stream.as_ref().and_then(|s| s.latest_payload());

                let mut should_skip_static = false;
                let frame_msg: Option<(u64, StreamFramePayload)> = match wgc_hit {
                    Some((seq, StreamFramePayload::Nv12(nv12))) => {
                        let static_unchanged = seq == last_sent_seq
                            && !needs_overlay
                            && last_sent_at
                                .is_some_and(|t| t.elapsed() < Duration::from_millis(200));
                        if static_unchanged {
                            should_skip_static = true;
                            None
                        } else if !needs_overlay {
                            Some((seq, StreamFramePayload::Nv12(nv12)))
                        } else {
                            None
                        }
                    }
                    Some((seq, StreamFramePayload::Bgra(arc_img))) => {
                        let static_unchanged = seq == last_sent_seq
                            && !needs_overlay
                            && last_sent_at
                                .is_some_and(|t| t.elapsed() < Duration::from_millis(200));
                        if static_unchanged {
                            should_skip_static = true;
                            None
                        } else if needs_overlay {
                            let mut owned = (*arc_img).clone();
                            apply_recording_overlays(
                                &mut owned,
                                origin,
                                include_cursor,
                                &ripples,
                                &mut last_keystroke,
                            );
                            Some((seq, StreamFramePayload::Bgra(Arc::new(owned))))
                        } else {
                            Some((seq, StreamFramePayload::Bgra(arc_img)))
                        }
                    }
                    None => {
                        if let Ok(mut owned) = capture_rect(rect, CaptureBackend::Gdi) {
                            if needs_overlay {
                                apply_recording_overlays(
                                    &mut owned,
                                    origin,
                                    include_cursor,
                                    &ripples,
                                    &mut last_keystroke,
                                );
                            }
                            Some((0, StreamFramePayload::Bgra(Arc::new(owned))))
                        } else {
                            None
                        }
                    }
                };

                let active_elapsed = clock.elapsed();
                if !should_skip_static {
                    if let Some((seq, payload)) = frame_msg {
                        match enc_tx.try_send(EncodeMsg::Frame {
                            payload,
                            elapsed: active_elapsed,
                            fallback_ms,
                        }) {
                            Ok(()) => {
                                if seq != 0 {
                                    last_sent_seq = seq;
                                }
                                last_sent_at = Some(Instant::now());
                            }
                            Err(mpsc::TrySendError::Full(_)) => {}
                            Err(mpsc::TrySendError::Disconnected(_)) => break,
                        }
                    }
                }
                if let Ok(mut g) = shared.lock() {
                    g.elapsed_ms = active_elapsed.as_millis() as u64;
                }
            }

            next_deadline += frame_step;
            let now = Instant::now();
            if now < next_deadline {
                sleep_timer.sleep_for(next_deadline - now);
            } else {
                // Capture/encoding fell behind target FPS; reset deadline without burst-catching up
                // because timestamps already track real wall-clock `clock.elapsed()`.
                next_deadline = now;
            }
        }

        if let Some(s) = wgc_stream {
            s.stop();
        }
        clock.sync_paused(paused_flag.load(Ordering::Acquire));
        let _ = enc_tx.send(EncodeMsg::Finish {
            final_elapsed: clock.elapsed(),
        });
        let _ = enc_thread.join();
    })
}

fn apply_recording_overlays(
    frame: &mut capture::CapturedImage,
    origin: Point,
    include_cursor: bool,
    ripples: &[(Instant, Point, bool)],
    last_keystroke: &mut Option<(String, Instant)>,
) {
    if include_cursor {
        composite_system_cursor(frame, origin);
    }
    if !ripples.is_empty() {
        for &(t, pt, is_right) in ripples {
            let prog = (t.elapsed().as_secs_f32() / 0.36).clamp(0.0, 1.0);
            draw_click_ripple(frame, origin, pt, prog, is_right);
        }
    }
    if let Some((ref label, t)) = last_keystroke {
        if t.elapsed() < Duration::from_millis(900) {
            draw_keystroke_hud(frame, label);
        } else {
            *last_keystroke = None;
        }
    }
}

impl RecordWindowApp {
    fn stop_and_finish(&mut self, ctx: &egui::Context, save: bool) {
        self.stop_flag.store(true, Ordering::Release);
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
        let frames = self
            .shared
            .lock()
            .ok()
            .and_then(|g| g.result_frames)
            .unwrap_or(0);

        let act = if save && frames > 0 {
            let picker_opt = match self.format {
                RecordFormat::Gif => self.on_pick_save_path.as_ref(),
                RecordFormat::Mp4 => self
                    .on_pick_mp4_path
                    .as_ref()
                    .or(self.on_pick_save_path.as_ref()),
            };
            let final_path = if let Some(picker) = picker_opt {
                if let Some(chosen) = picker(&self.save_path) {
                    if chosen != self.save_path {
                        let _ = std::fs::rename(&self.save_path, &chosen).or_else(|_| {
                            std::fs::copy(&self.save_path, &chosen).map(|_| {
                                let _ = std::fs::remove_file(&self.save_path);
                            })
                        });
                    }
                    chosen
                } else {
                    self.save_path.clone()
                }
            } else {
                self.save_path.clone()
            };
            RecordFinishAction::Saved {
                path: final_path,
                frames,
            }
        } else {
            let _ = std::fs::remove_file(&self.save_path);
            RecordFinishAction::Cancelled
        };

        if let Ok(mut g) = self.outcome.lock() {
            *g = act;
        }
        ctx.send_viewport_cmd(ViewportCommand::Close);
    }
}

impl Drop for RecordWindowApp {
    fn drop(&mut self) {
        self.stop_flag.store(true, Ordering::Release);
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

impl eframe::App for RecordWindowApp {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        ctx.request_repaint_after(Duration::from_millis(80));

        if !self.positioned {
            self.positioned = true;
            let ppp = ctx.pixels_per_point().max(1.0);
            let logical_w = if self.format == RecordFormat::Mp4 {
                732.0
            } else {
                620.0
            };
            let phys_w = (logical_w * ppp).round() as i32;
            let phys_h = (52.0 * ppp).round() as i32;
            let (px, py) = compute_rec_pos(self.capture_rect, self.desktop_rect, phys_w, phys_h);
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

        let esc_now = unsafe { (GetAsyncKeyState(VK_ESCAPE.0 as i32) as u16 & 0x8000) != 0 };
        let global_esc = esc_now && !self.prev_esc_down;
        self.prev_esc_down = esc_now;

        let (egui_esc, enter) =
            ctx.input(|i| (i.key_pressed(Key::Escape), i.key_pressed(Key::Enter)));
        if global_esc || (!esc_now && egui_esc) {
            self.stop_and_finish(&ctx, false);
            return;
        }
        if enter {
            self.stop_and_finish(&ctx, true);
            return;
        }

        let (frames, current_fps, gpu_nv12_active, elapsed_ms, status, err) =
            if let Ok(g) = self.shared.lock() {
                (
                    g.frames,
                    g.current_fps,
                    g.gpu_nv12_active,
                    g.elapsed_ms,
                    g.status.clone(),
                    g.error.clone(),
                )
            } else {
                (0, 0.0, false, 0, String::new(), None)
            };

        let mut restart_after_countdown = false;
        let countdown_secs = if let Some(deadline) = self.countdown_ends_at {
            let now = Instant::now();
            if now >= deadline {
                self.countdown_ends_at = None;
                restart_after_countdown = true;
                None
            } else {
                Some(((deadline - now).as_secs_f32()).ceil() as u64)
            }
        } else {
            None
        };

        let mut finish_req: Option<bool> = None;
        let paused = self.paused_flag.load(Ordering::Acquire);
        let cur_fps = self.fps_target.load(Ordering::Acquire);
        let click_fx = self.highlight_clicks_flag.load(Ordering::Acquire);
        let key_hud = self.show_keystrokes_flag.load(Ordering::Acquire);

        let drag_bg = ui.interact(ui.max_rect(), ui.scope_id().with("rec_drag"), Sense::drag());
        if drag_bg.drag_started_by(egui::PointerButton::Primary) {
            ctx.send_viewport_cmd(ViewportCommand::StartDrag);
        }

        egui::Frame::NONE
            .fill(theme::SURFACE_CARD)
            .corner_radius(CornerRadius::same(8))
            .stroke(Stroke::new(1.0, theme::BORDER_FLOAT))
            .inner_margin(Margin::symmetric(12, 10))
            .show(ui, |ui| {
                let mut switch_fmt_req = restart_after_countdown.then_some(self.format);
                let mut restart_for_audio = false;
                ui.horizontal_centered(|ui| {
                    ui.spacing_mut().item_spacing.x = 6.0;

                    // 录制状态指示点（录制中柔和呼吸，暂停时常亮琥珀黄）
                    let pulse = (ctx.input(|i| i.time) * 3.8).sin() as f32 * 0.5 + 0.5;
                    let dot_col = if paused {
                        theme::WARNING
                    } else {
                        theme::DANGER
                    };
                    let (dot_r, _) = ui.allocate_exact_size(Vec2::splat(14.0), Sense::hover());
                    if !paused {
                        ui.painter().circle_filled(
                            dot_r.center(),
                            6.5,
                            dot_col.gamma_multiply(0.14 + 0.16 * pulse),
                        );
                    }
                    ui.painter().circle_filled(dot_r.center(), 4.0, dot_col);

                    // MM:SS.d 等宽计时器（倒计时期间显示 3 / 2 / 1）
                    let timer_text = if let Some(sec) = countdown_secs {
                        format!("准备 {sec}s")
                    } else {
                        let total_tenths = elapsed_ms / 100;
                        let mins = total_tenths / 600;
                        let secs_rem = (total_tenths % 600) / 10;
                        let tenths = total_tenths % 10;
                        format!("{mins:02}:{secs_rem:02}.{tenths}")
                    };
                    let timer_resp = ui.add(
                        egui::Label::new(
                            RichText::new(timer_text)
                                .monospace()
                                .size(13.5)
                                .strong()
                                .color(if paused || countdown_secs.is_some() {
                                    theme::WARNING
                                } else {
                                    theme::TEXT_PRIMARY
                                }),
                        )
                        .selectable(false)
                        .sense(Sense::drag()),
                    );
                    if timer_resp.drag_started_by(egui::PointerButton::Primary) {
                        ctx.send_viewport_cmd(ViewportCommand::StartDrag);
                    }
                    if let Some(e) = &err {
                        let _ = timer_resp.on_hover_text(e);
                    } else if !status.is_empty() {
                        let path_note = if self.format == RecordFormat::Mp4 {
                            if gpu_nv12_active {
                                " · GPU NV12"
                            } else {
                                " · CPU NV12"
                            }
                        } else {
                            " · 脏矩形 GIF"
                        };
                        let _ = timer_resp.on_hover_text(format!(
                            "{}×{} · {frames} 帧{path_note}\n{status}\n拖动胶囊可移动位置",
                            self.capture_rect.width, self.capture_rect.height
                        ));
                    }

                    let stats_text = if current_fps >= 1.0 && countdown_secs.is_none() {
                        format!("{frames}f · {:.0}fps", current_fps)
                    } else {
                        format!("{frames}f")
                    };
                    ui.label(
                        RichText::new(stats_text)
                            .monospace()
                            .size(11.0)
                            .color(theme::TEXT_SECONDARY),
                    );

                    // 竖向发丝分隔线
                    let (sep_r, _) = ui.allocate_exact_size(Vec2::new(4.0, 20.0), Sense::hover());
                    ui.painter().line_segment(
                        [
                            egui::pos2(sep_r.center().x, sep_r.top() + 2.0),
                            egui::pos2(sep_r.center().x, sep_r.bottom() - 2.0),
                        ],
                        Stroke::new(1.0, theme::BORDER_SUBTLE),
                    );

                    // 格式切换胶囊
                    let fmt_label = match self.format {
                        RecordFormat::Gif => "GIF",
                        RecordFormat::Mp4 => "MP4",
                    };
                    if theme::segmented_chip(ui, fmt_label, self.format == RecordFormat::Mp4, true)
                        .on_hover_text("切换输出格式 (GIF / MP4) 并重新开始录制")
                        .clicked()
                    {
                        switch_fmt_req = Some(match self.format {
                            RecordFormat::Gif => RecordFormat::Mp4,
                            RecordFormat::Mp4 => RecordFormat::Gif,
                        });
                    }

                    if theme::segmented_chip(ui, "3s", countdown_secs.is_some(), true)
                        .on_hover_text("3 秒倒计时后从头重新录制（方便提前切回目标窗口）")
                        .clicked()
                    {
                        if countdown_secs.is_some() {
                            self.countdown_ends_at = None;
                            self.paused_flag.store(false, Ordering::Release);
                        } else {
                            self.paused_flag.store(true, Ordering::Release);
                            self.countdown_ends_at = Some(Instant::now() + Duration::from_secs(3));
                        }
                    }

                    // 帧率切换胶囊
                    let next_fps = match cur_fps {
                        0..=12 => 15,
                        13..=19 => 24,
                        20..=27 => 30,
                        _ => 10,
                    };
                    if theme::segmented_chip(
                        ui,
                        &format!("{cur_fps}fps"),
                        false,
                        self.format == RecordFormat::Gif,
                    )
                    .on_hover_text("切换录制帧率 (10 / 15 / 24 / 30 FPS；MP4 固定初始帧率)")
                    .clicked()
                    {
                        self.fps_target.store(next_fps, Ordering::Release);
                    }

                    // 点击波纹开关
                    if theme::segmented_chip(ui, "波纹", click_fx, true)
                        .on_hover_text("录制鼠标左右键点击波纹动画")
                        .clicked()
                    {
                        self.highlight_clicks_flag
                            .store(!click_fx, Ordering::Release);
                    }

                    // 键盘按键 HUD 开关
                    if theme::segmented_chip(ui, "按键", key_hud, true)
                        .on_hover_text("在录制画面底部实时显示快捷键/按键提示胶囊")
                        .clicked()
                    {
                        self.show_keystrokes_flag.store(!key_hud, Ordering::Release);
                    }

                    if self.format == RecordFormat::Mp4 {
                        let sys_on = self.system_audio_flag.load(Ordering::Acquire);
                        let mic_on = self.microphone_flag.load(Ordering::Acquire);
                        if theme::segmented_chip(ui, "系统音", sys_on, true)
                            .on_hover_text("录制系统播放的声音 (WASAPI 内录)")
                            .clicked()
                        {
                            let next = !sys_on;
                            self.system_audio_flag.store(next, Ordering::Release);
                            if next && !self.audio_stream_opened {
                                restart_for_audio = true;
                            }
                        }
                        if theme::segmented_chip(ui, "麦克风", mic_on, true)
                            .on_hover_text("录制默认麦克风输入")
                            .clicked()
                        {
                            let next = !mic_on;
                            self.microphone_flag.store(next, Ordering::Release);
                            if next && !self.audio_stream_opened {
                                restart_for_audio = true;
                            }
                        }
                    }

                    // 右侧主操作组：取消 / 暂停继续 / 完成保存
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.spacing_mut().item_spacing.x = 5.0;
                        if tool_icon_button_toned(
                            ui,
                            IconKind::Close,
                            false,
                            true,
                            IconButtonTone::Danger,
                            28.0,
                            "取消并丢弃录制 (Esc)",
                        )
                        .clicked()
                        {
                            finish_req = Some(false);
                        }
                        if action_pill_button_toned(
                            ui,
                            IconKind::Check,
                            "完成",
                            IconButtonTone::Success,
                            true,
                        )
                        .on_hover_text("停止录制并保存 (Enter)")
                        .clicked()
                        {
                            finish_req = Some(true);
                        }
                        if tool_icon_button_toned(
                            ui,
                            if paused {
                                IconKind::Play
                            } else {
                                IconKind::Pause
                            },
                            paused,
                            true,
                            IconButtonTone::Default,
                            28.0,
                            if paused {
                                "继续录制"
                            } else {
                                "暂停录制"
                            },
                        )
                        .clicked()
                        {
                            self.paused_flag.store(!paused, Ordering::Release);
                        }
                    });
                });

                if restart_for_audio && switch_fmt_req.is_none() {
                    switch_fmt_req = Some(RecordFormat::Mp4);
                }

                if let Some(next_fmt) = switch_fmt_req {
                    self.stop_flag.store(true, Ordering::Release);
                    if let Some(worker) = self.worker.take() {
                        let _ = worker.join();
                    }
                    let _ = std::fs::remove_file(&self.save_path);
                    self.format = next_fmt;
                    self.save_path = match next_fmt {
                        RecordFormat::Gif => self.save_path.with_extension("gif"),
                        RecordFormat::Mp4 => self.save_path.with_extension("mp4"),
                    };
                    self.audio_stream_opened = next_fmt == RecordFormat::Mp4
                        && (self.system_audio_flag.load(Ordering::Acquire)
                            || self.microphone_flag.load(Ordering::Acquire));
                    self.positioned = false;
                    self.stop_flag = Arc::new(AtomicBool::new(false));
                    self.paused_flag.store(false, Ordering::Release);
                    if let Ok(mut g) = self.shared.lock() {
                        g.frames = 0;
                        g.current_fps = 0.0;
                        g.gpu_nv12_active = false;
                        g.elapsed_ms = 0;
                        g.result_frames = None;
                        g.error = None;
                        g.status = match next_fmt {
                            RecordFormat::Gif => "已切换为 GIF 录屏...".to_string(),
                            RecordFormat::Mp4 => {
                                if self.audio_stream_opened {
                                    "已切换/开启 MP4 音视频录制...".to_string()
                                } else {
                                    "已切换为 MP4 (H.264) 录屏...".to_string()
                                }
                            }
                        };
                    }
                    self.worker = Some(spawn_record_worker(
                        self.capture_rect,
                        self.save_path.clone(),
                        self.format,
                        self.include_cursor,
                        Arc::clone(&self.highlight_clicks_flag),
                        Arc::clone(&self.show_keystrokes_flag),
                        Arc::clone(&self.system_audio_flag),
                        Arc::clone(&self.microphone_flag),
                        self.audio_stream_opened,
                        Arc::clone(&self.shared),
                        Arc::clone(&self.stop_flag),
                        Arc::clone(&self.paused_flag),
                        Arc::clone(&self.fps_target),
                    ));
                }
            });

        if let Some(save) = finish_req {
            self.stop_and_finish(&ctx, save);
        }
    }
}

fn poll_active_keystroke_label(prev_down: &mut Vec<i32>) -> Option<String> {
    unsafe {
        let is_down = |vk: i32| (GetAsyncKeyState(vk) as u16 & 0x8000) != 0;
        let ctrl = is_down(VK_CONTROL.0 as i32);
        let alt = is_down(VK_MENU.0 as i32);
        let shift = is_down(VK_SHIFT.0 as i32);
        let win = is_down(VK_LWIN.0 as i32) || is_down(VK_RWIN.0 as i32);

        let mut candidates: Vec<(i32, &'static str)> = vec![
            (VK_RETURN.0 as i32, "Enter"),
            (VK_SPACE.0 as i32, "Space"),
            (VK_TAB.0 as i32, "Tab"),
            (VK_BACK.0 as i32, "Backspace"),
            (VK_DELETE.0 as i32, "Del"),
            (VK_ESCAPE.0 as i32, "Esc"),
            (VK_LEFT.0 as i32, "Left"),
            (VK_UP.0 as i32, "Up"),
            (VK_RIGHT.0 as i32, "Right"),
            (VK_DOWN.0 as i32, "Down"),
        ];
        let f_labels = [
            "F1", "F2", "F3", "F4", "F5", "F6", "F7", "F8", "F9", "F10", "F11", "F12",
        ];
        for (idx, lbl) in f_labels.iter().enumerate() {
            candidates.push((0x70 + idx as i32, *lbl));
        }

        let mut newly_pressed: Option<String> = None;
        let mut current_down: Vec<i32> = Vec::new();

        for (vk, name) in &candidates {
            if is_down(*vk) {
                current_down.push(*vk);
                if !prev_down.contains(vk) && newly_pressed.is_none() {
                    newly_pressed = Some((*name).to_string());
                }
            }
        }
        for code in 0x30_i32..=0x39_i32 {
            if is_down(code) {
                current_down.push(code);
                if !prev_down.contains(&code) && newly_pressed.is_none() {
                    newly_pressed = Some(((code as u8) as char).to_string());
                }
            }
        }
        for code in 0x41_i32..=0x5A_i32 {
            if is_down(code) {
                current_down.push(code);
                if !prev_down.contains(&code) && newly_pressed.is_none() {
                    newly_pressed = Some(((code as u8) as char).to_string());
                }
            }
        }

        *prev_down = current_down;
        let key_lbl = newly_pressed?;

        let mut parts: Vec<String> = Vec::new();
        if ctrl {
            parts.push("Ctrl".to_string());
        }
        if alt {
            parts.push("Alt".to_string());
        }
        if shift {
            parts.push("Shift".to_string());
        }
        if win {
            parts.push("Win".to_string());
        }
        parts.push(key_lbl);
        Some(parts.join("+"))
    }
}
