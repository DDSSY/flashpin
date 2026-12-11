use std::borrow::Cow;
use std::ffi::c_void;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use annotator::{
    apply_watermark, beautify_image, render_annotations, render_pixel_effects_only,
    AnnotationHandle, AnnotationItem, AnnotationShape, AnnotationStack, AnnotationTool,
    BeautifyOptions, RgbaColor, WatermarkOptions,
};
use anyhow::anyhow;
use capture::{CapturedImage, Rect};
use eframe::egui;
use egui::{
    Align2, Color32, ColorImage, CornerRadius, CursorIcon, FontId, Key, Pos2, Rect as EguiRect,
    RichText, Sense, Stroke, StrokeKind, TextureHandle, TextureOptions, Vec2, ViewportCommand,
    WindowLevel,
};
use ocr::{
    detect_sensitive_boxes, format_ocr_paragraphs, format_ocr_table_tsv, OcrEngine, OcrResult,
};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use windows::core::{w, BOOL, PCWSTR};
use windows::Win32::Foundation::{
    CloseHandle, COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM,
};
use windows::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MonitorFromPoint, MONITORINFO, MONITOR_DEFAULTTONEAREST,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::{
    GetCurrentProcessId, OpenEventW, SetEvent, EVENT_MODIFY_STATE,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_CONTROL, VK_MENU};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, EnumWindows, FindWindowW,
    GetCursorPos, GetMessageW, GetWindowLongW, GetWindowRect, GetWindowTextW,
    GetWindowThreadProcessId, IsWindowVisible, PostMessageW, PostQuitMessage, RegisterClassW,
    RegisterWindowMessageW, SetLayeredWindowAttributes, SetWindowLongW, SetWindowPos,
    ShowWindowAsync, TranslateMessage, GWL_EXSTYLE, HWND_TOPMOST, LWA_ALPHA, MSG, SWP_NOACTIVATE,
    SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER, SWP_SHOWWINDOW, SW_HIDE, SW_SHOWNOACTIVATE,
    WINDOW_EX_STYLE, WM_CLOSE, WM_DESTROY, WNDCLASSW, WS_EX_LAYERED, WS_EX_TRANSPARENT, WS_POPUP,
};

use crate::icons::{
    action_pill_button, apply_polished_dark_theme, tool_icon_button, tool_icon_button_toned,
    IconButtonTone, IconKind,
};
use crate::inline_translate::{
    bake_inline_translations_into_image, group_ocr_lines_into_blocks, paint_inline_translations,
    translate_blocks_streaming, InlineTranslateEvent, InlineTranslationBlock,
};
use crate::overlay::{
    install_cjk_fonts, paint_annotation_item, paint_eraser_reticle, paint_eraser_target_highlight,
    tool_to_icon,
};
use crate::pin_menu::{close_active_pin_menu, open_pin_context_menu, PinMenuAction, PinMenuSpec};
use crate::pin_state::{
    point_hits_ocr_text, select_ocr_words_in_drag, PinViewState, SelectedOcrSpan,
};
use crate::state::{
    constrain_drag_end, format_pixel_color, normalize_drag_rect, ColorFormat, TranslateStreamFn,
    TranslateTextFn,
};
use crate::theme::{self, ButtonTone};

pub type CopyImageFn = Arc<dyn Fn(&CapturedImage) -> anyhow::Result<()> + Send + Sync>;
pub type CopyTextFn = Arc<dyn Fn(&str) -> anyhow::Result<()> + Send + Sync>;
pub type SaveImageFn = Arc<dyn Fn(&CapturedImage) -> anyhow::Result<PathBuf> + Send + Sync>;
pub type PinSaveAsFn = Arc<dyn Fn(&CapturedImage) -> anyhow::Result<Option<PathBuf>> + Send + Sync>;
pub type RenderNoteFn = Arc<dyn Fn(&str) -> anyhow::Result<CapturedImage> + Send + Sync>;

/// Options used to spawn a borderless, topmost Pin window.
pub struct PinWindowOptions {
    pub image: CapturedImage,
    pub initial_screen_pos: Option<(i32, i32)>,
    pub initial_ocr: Option<OcrResult>,
    pub ocr_engine: Option<Arc<dyn OcrEngine>>,
    pub auto_ocr: bool,
    pub on_copy_image: CopyImageFn,
    pub on_copy_text: CopyTextFn,
    pub on_save_image: SaveImageFn,
    pub on_save_as: Option<PinSaveAsFn>,
    pub on_translate_text: Option<TranslateTextFn>,
    pub on_translate_stream: Option<TranslateStreamFn>,
    pub ready_event_name: Option<String>,
    pub initial_note_text: Option<String>,
    pub initial_group: u8,
    pub default_watermark: WatermarkOptions,
    pub on_render_note_image: Option<RenderNoteFn>,
}

enum PinOcrState {
    Idle,
    Running,
    Ready(OcrResult),
    Error(String),
}

#[derive(Default)]
enum PinTranslateState {
    #[default]
    Idle,
    Running(String),
    Ready(String),
    Error(String),
}

enum PinTranslateMsg {
    Delta(String),
    Done(String),
    Err(String),
}

struct Toast {
    message: String,
    expires_at: Instant,
}

struct PinDraft {
    tool: AnnotationTool,
    color: RgbaColor,
    stroke_px: f32,
    loupe_zoom: f32,
    filled: bool,
    dashed: bool,
    shadow: bool,
    constrain_shift: bool,
    start_img: (f32, f32),
    current_img: (f32, f32),
    points_img: Vec<(f32, f32)>,
}

impl PinDraft {
    fn to_item(&self, bounds: Rect) -> Option<AnnotationItem> {
        let bw = bounds.width as f32;
        let bh = bounds.height as f32;
        let end_pt = constrain_drag_end(
            self.tool,
            self.start_img,
            self.current_img,
            self.constrain_shift,
        );
        let shape = match self.tool {
            AnnotationTool::Rectangle => {
                let r = normalize_drag_rect(self.start_img, end_pt, bw, bh)?;
                AnnotationShape::Rectangle {
                    rect: r,
                    filled: self.filled,
                }
            }
            AnnotationTool::Ellipse => {
                let r = normalize_drag_rect(self.start_img, end_pt, bw, bh)?;
                AnnotationShape::Ellipse {
                    rect: r,
                    filled: self.filled,
                }
            }
            AnnotationTool::Mosaic => {
                let r = normalize_drag_rect(self.start_img, end_pt, bw, bh)?;
                AnnotationShape::Mosaic {
                    rect: r,
                    block_size: 12,
                }
            }
            AnnotationTool::Blur => {
                let r = normalize_drag_rect(self.start_img, end_pt, bw, bh)?;
                AnnotationShape::Blur {
                    rect: r,
                    radius: 10,
                }
            }
            AnnotationTool::Spotlight => {
                let r = normalize_drag_rect(self.start_img, end_pt, bw, bh)?;
                AnnotationShape::Spotlight {
                    rect: r,
                    dim_alpha: 140,
                }
            }
            AnnotationTool::Loupe => {
                let dx = end_pt.0 - self.start_img.0;
                let dy = end_pt.1 - self.start_img.1;
                let dist = (dx * dx + dy * dy).sqrt();
                let target = if dist < 20.0 { self.start_img } else { end_pt };
                let radius = if self.stroke_px <= 3.0 {
                    56.0
                } else if self.stroke_px <= 5.5 {
                    74.0
                } else {
                    96.0
                };
                AnnotationShape::Loupe {
                    source: self.start_img,
                    target,
                    radius,
                    zoom: self.loupe_zoom,
                }
            }
            AnnotationTool::Arrow => {
                let dx = end_pt.0 - self.start_img.0;
                let dy = end_pt.1 - self.start_img.1;
                if (dx * dx + dy * dy).sqrt() < 4.0 {
                    return None;
                }
                AnnotationShape::Arrow {
                    start: self.start_img,
                    end: end_pt,
                }
            }
            AnnotationTool::Freehand => {
                if self.points_img.len() < 2 {
                    return None;
                }
                AnnotationShape::Freehand {
                    points: self.points_img.clone(),
                }
            }
            AnnotationTool::Highlighter => {
                if self.points_img.len() < 2 {
                    return None;
                }
                AnnotationShape::Highlighter {
                    points: self.points_img.clone(),
                }
            }
            _ => return None,
        };
        Some(AnnotationItem {
            color: self.color,
            stroke_px: self.stroke_px,
            dashed: self.dashed,
            shadow: self.shadow,
            shape,
        })
    }
}

struct PinBroadcastGuard {
    listener_hwnd_raw: isize,
    thread: Option<JoinHandle<()>>,
}

impl PinBroadcastGuard {
    fn spawn(pin_hwnd: HWND, pin_group: Arc<AtomicU8>) -> Self {
        let pin_raw = pin_hwnd.0 as isize;
        let (tx, rx) = mpsc::channel::<isize>();
        let thread = thread::spawn(move || {
            run_pin_broadcast_loop(pin_raw, pin_group, tx);
        });
        let listener_hwnd_raw = rx.recv_timeout(Duration::from_millis(500)).unwrap_or(0);
        Self {
            listener_hwnd_raw,
            thread: Some(thread),
        }
    }
}

impl Drop for PinBroadcastGuard {
    fn drop(&mut self) {
        if self.listener_hwnd_raw != 0 {
            unsafe {
                let _ = PostMessageW(
                    Some(HWND(self.listener_hwnd_raw as *mut _)),
                    WM_CLOSE,
                    WPARAM(0),
                    LPARAM(0),
                );
            }
        }
        if let Some(h) = self.thread.take() {
            let _ = h.join();
        }
    }
}

fn run_pin_broadcast_loop(pin_raw: isize, pin_group: Arc<AtomicU8>, ready_tx: mpsc::Sender<isize>) {
    struct BroadcastState {
        pin_raw: isize,
        pin_group: Arc<AtomicU8>,
        toggle_msg: u32,
        hidden: bool,
    }

    unsafe extern "system" fn wnd_proc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        let ptr = windows::Win32::UI::WindowsAndMessaging::GetWindowLongPtrW(
            hwnd,
            windows::Win32::UI::WindowsAndMessaging::GWLP_USERDATA,
        ) as *mut BroadcastState;
        if !ptr.is_null() {
            let st = &mut *ptr;
            if msg == st.toggle_msg {
                let arg = wparam.0;
                let my_group = st.pin_group.load(Ordering::Relaxed);
                let applies = match arg {
                    0 | 10 | 11 => true,
                    g @ 1..=4 => (g as u8) == my_group,
                    _ => false,
                };
                if !applies {
                    return LRESULT(0);
                }
                match arg {
                    10 => st.hidden = false,
                    11 => st.hidden = true,
                    _ => st.hidden = !st.hidden,
                }
                let cmd = if st.hidden {
                    SW_HIDE
                } else {
                    SW_SHOWNOACTIVATE
                };
                let _ = ShowWindowAsync(HWND(st.pin_raw as *mut _), cmd);
                return LRESULT(0);
            }
        }
        match msg {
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

    unsafe {
        let Ok(hmod) = GetModuleHandleW(None) else {
            let _ = ready_tx.send(0);
            return;
        };
        let cls = w!("FlashPinToggleListenerClass");
        let wc = WNDCLASSW {
            lpfnWndProc: Some(wnd_proc),
            hInstance: hmod.into(),
            lpszClassName: cls,
            ..Default::default()
        };
        let _ = RegisterClassW(&wc);
        let toggle_msg = RegisterWindowMessageW(w!("FlashPin_ToggleAllPins"));
        let Ok(hwnd) = CreateWindowExW(
            WINDOW_EX_STYLE::default(),
            cls,
            w!(""),
            WS_POPUP,
            0,
            0,
            0,
            0,
            None,
            None,
            Some(hmod.into()),
            None,
        ) else {
            let _ = ready_tx.send(0);
            return;
        };

        let mut st = Box::new(BroadcastState {
            pin_raw,
            pin_group,
            toggle_msg,
            hidden: false,
        });
        windows::Win32::UI::WindowsAndMessaging::SetWindowLongPtrW(
            hwnd,
            windows::Win32::UI::WindowsAndMessaging::GWLP_USERDATA,
            (&mut *st as *mut BroadcastState) as isize,
        );
        let _ = ready_tx.send(hwnd.0 as isize);

        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        drop(st);
    }
}

type PinPendingText = ((f32, f32), String, f32, bool, Option<usize>);
type InlineTranslateRx = Receiver<InlineTranslateEvent>;

struct DragMoveState {
    start_cursor: (i32, i32),
    start_win_pos: (i32, i32),
    win_size: (i32, i32),
    sibling_rects: Vec<Rect>,
}

/// Reusable borderless topmost Pin state powering both resident in-process
/// multi-pin host viewports and standalone `--pin` fallback windows.
pub struct PinInstance {
    pin_id: u64,
    hosted_mode: bool,
    window_title: Option<String>,
    image: Arc<CapturedImage>,
    view: PinViewState,
    hwnd_raw: isize,
    last_dpi_scale: f32,
    initial_screen_pos: Option<(i32, i32)>,
    reveal_frames: u8,
    painted_frames_ext: Option<Arc<AtomicU8>>,
    wants_close: bool,
    group_hidden: bool,
    pending_group_toggle: Option<u8>,
    auto_ocr_pending: bool,
    ready_event_name: Option<String>,
    _broadcast_guard: Option<PinBroadcastGuard>,
    pin_group: Arc<AtomicU8>,

    texture: Option<TextureHandle>,
    effect_preview: Option<(u64, TextureHandle)>,
    ocr_engine: Option<Arc<dyn OcrEngine>>,
    on_translate_text: Option<TranslateTextFn>,
    on_translate_stream: Option<TranslateStreamFn>,
    ocr_state: PinOcrState,
    ocr_rx: Option<Receiver<std::result::Result<OcrResult, String>>>,
    show_ocr_panel: bool,
    ocr_editable_text: String,
    auto_translate_after_ocr: bool,
    auto_inline_after_ocr: bool,
    translate_state: PinTranslateState,
    translate_rx: Option<Receiver<PinTranslateMsg>>,
    show_translate_panel: bool,
    inline_translate_overlay: bool,
    inline_translations: Vec<InlineTranslationBlock>,
    inline_tr_rx: Option<InlineTranslateRx>,
    inline_tr_running: bool,
    inline_tr_done: usize,
    inline_tr_total: usize,

    note_text: Option<String>,
    editing_note: bool,
    note_draft: String,
    on_render_note_image: Option<RenderNoteFn>,

    dragging_ocr_start: Option<(f32, f32)>,
    selected_span: SelectedOcrSpan,
    toast: Option<Toast>,

    annotating: bool,
    annotations: AnnotationStack,
    active_tool: AnnotationTool,
    active_color: RgbaColor,
    stroke_px: f32,
    loupe_zoom: f32,
    filled_shapes: bool,
    dashed_shapes: bool,
    shadow_shapes: bool,
    text_font_size: f32,
    draft_pin: Option<PinDraft>,
    selected_annotation: Option<usize>,
    dragging_annotation: Option<(usize, (f32, f32))>,
    dragging_handle: Option<(usize, AnnotationHandle)>,
    pending_text: Option<PinPendingText>,

    crop_mode: bool,
    crop_drag_start: Option<(f32, f32)>,
    crop_rect: Option<Rect>,

    color_pick_mode: bool,
    color_format: ColorFormat,
    prev_shift_down: bool,

    pending_auto_redact: bool,
    beautify_opts: BeautifyOptions,
    watermark_opts: WatermarkOptions,
    raw_before_beautify: Option<Arc<CapturedImage>>,
    compare_mode: bool,
    pre_compare_opacity: f32,
    drag_move: Option<DragMoveState>,

    menu_rx: Option<Receiver<PinMenuAction>>,
    menu_open: Arc<AtomicBool>,

    on_copy_image: CopyImageFn,
    on_copy_text: CopyTextFn,
    on_save_image: SaveImageFn,
    on_save_as: Option<PinSaveAsFn>,
}

/// Launches a standalone borderless topmost Pin window (`eframe / winit + wgpu + egui`)
/// and blocks until closed. Used as fallback when no resident snip host is running.
pub fn run_pin_window(options: PinWindowOptions) -> anyhow::Result<()> {
    let init_w = options.image.width.max(48) as f32;
    let init_h = options.image.height.max(48) as f32;
    let dpi_scale = theme::system_dpi_scale();

    let mut viewport = egui::ViewportBuilder::default()
        .with_title("flashpin pin")
        .with_icon(crate::icons::app_icon_data())
        .with_visible(false)
        .with_decorations(false)
        .with_always_on_top()
        .with_taskbar(false)
        .with_drag_and_drop(false)
        .with_resizable(false)
        .with_inner_size([init_w / dpi_scale, init_h / dpi_scale]);

    if let Some((x, y)) = options.initial_screen_pos {
        viewport = viewport.with_position([x as f32 / dpi_scale, y as f32 / dpi_scale]);
    }

    let native_options = eframe::NativeOptions {
        viewport,
        wgpu_options: crate::theme::low_memory_wgpu_options(),
        ..Default::default()
    };

    let mut holder = Some(options);

    eframe::run_native(
        "flashpin pin",
        native_options,
        Box::new(move |cc| {
            install_cjk_fonts(&cc.egui_ctx);
            apply_polished_dark_theme(&cc.egui_ctx);
            let opts = holder.take().expect("eframe creator runs once");

            let hwnd = cc.window_handle().ok().and_then(|wh| match wh.as_raw() {
                RawWindowHandle::Win32(h) => Some(HWND(h.hwnd.get() as *mut _)),
                _ => None,
            });

            if let Some(h) = hwnd {
                theme::disable_window_transitions(h);
                theme::apply_pin_shadow(h);
                theme::set_window_cloaked(h, true);
                let bw = opts.image.width.max(1) as i32;
                let bh = opts.image.height.max(1) as i32;
                unsafe {
                    if let Some((x, y)) = opts.initial_screen_pos {
                        let _ = SetWindowPos(
                            h,
                            Some(HWND_TOPMOST),
                            x,
                            y,
                            bw,
                            bh,
                            SWP_NOACTIVATE | SWP_SHOWWINDOW,
                        );
                    } else {
                        let _ = SetWindowPos(
                            h,
                            Some(HWND_TOPMOST),
                            0,
                            0,
                            bw,
                            bh,
                            SWP_NOMOVE | SWP_NOACTIVATE | SWP_SHOWWINDOW,
                        );
                    }
                }
                cc.egui_ctx
                    .send_viewport_cmd(ViewportCommand::Visible(true));
            }

            let mut app = PinInstance::from_options(0, false, None, opts, hwnd, None);
            let _ = app.ensure_texture(&cc.egui_ctx);
            if app.auto_ocr_pending && matches!(app.ocr_state, PinOcrState::Idle) {
                app.auto_ocr_pending = false;
                app.trigger_ocr(&cc.egui_ctx);
            }

            Ok(Box::new(app))
        }),
    )
    .map_err(|e| anyhow!("failed to run pin window: {e}"))
}

impl eframe::App for PinInstance {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        self.run_ui(ui);
    }
}

impl Drop for PinInstance {
    fn drop(&mut self) {
        if self.menu_open.load(Ordering::Acquire) {
            close_active_pin_menu();
        }
    }
}

impl PinInstance {
    /// Creates an in-process hosted `PinInstance` driven by a deferred `egui` viewport.
    pub fn new_hosted(
        pin_id: u64,
        title: String,
        opts: PinWindowOptions,
        painted_frames: Arc<AtomicU8>,
    ) -> Self {
        Self::from_options(pin_id, true, Some(title), opts, None, Some(painted_frames))
    }

    fn from_options(
        pin_id: u64,
        hosted_mode: bool,
        window_title: Option<String>,
        opts: PinWindowOptions,
        hwnd: Option<HWND>,
        painted_frames_ext: Option<Arc<AtomicU8>>,
    ) -> Self {
        let image = Arc::new(opts.image);
        let view = PinViewState::new(image.width, image.height);
        let initial_ocr_text = opts
            .initial_ocr
            .as_ref()
            .map(|r| r.text.clone())
            .unwrap_or_default();
        let initial_ocr_state = match opts.initial_ocr {
            Some(res) => PinOcrState::Ready(res),
            None => PinOcrState::Idle,
        };
        let pin_group = Arc::new(AtomicU8::new(opts.initial_group.clamp(1, 4)));
        let broadcast_guard = if hosted_mode {
            None
        } else {
            hwnd.map(|h| PinBroadcastGuard::spawn(h, Arc::clone(&pin_group)))
        };
        let hwnd_raw = hwnd.map(|h| h.0 as isize).unwrap_or(0);
        let last_dpi_scale = hwnd
            .map(theme::window_dpi_scale)
            .unwrap_or_else(theme::system_dpi_scale);

        Self {
            pin_id,
            hosted_mode,
            window_title,
            image,
            view,
            hwnd_raw,
            last_dpi_scale,
            initial_screen_pos: opts.initial_screen_pos,
            reveal_frames: 0,
            painted_frames_ext,
            wants_close: false,
            group_hidden: false,
            pending_group_toggle: None,
            auto_ocr_pending: opts.auto_ocr,
            ready_event_name: opts.ready_event_name,
            _broadcast_guard: broadcast_guard,
            pin_group,
            texture: None,
            effect_preview: None,
            ocr_engine: opts.ocr_engine,
            on_translate_text: opts.on_translate_text,
            on_translate_stream: opts.on_translate_stream,
            ocr_state: initial_ocr_state,
            ocr_rx: None,
            show_ocr_panel: false,
            ocr_editable_text: initial_ocr_text,
            auto_translate_after_ocr: false,
            auto_inline_after_ocr: false,
            translate_state: PinTranslateState::Idle,
            translate_rx: None,
            show_translate_panel: false,
            inline_translate_overlay: false,
            inline_translations: Vec::new(),
            inline_tr_rx: None,
            inline_tr_running: false,
            inline_tr_done: 0,
            inline_tr_total: 0,
            note_text: opts.initial_note_text,
            editing_note: false,
            note_draft: String::new(),
            on_render_note_image: opts.on_render_note_image,
            dragging_ocr_start: None,
            selected_span: SelectedOcrSpan::default(),
            toast: None,
            annotating: false,
            annotations: AnnotationStack::new(),
            active_tool: AnnotationTool::Rectangle,
            active_color: RgbaColor::PALETTE[0],
            stroke_px: 3.0,
            loupe_zoom: 2.5,
            filled_shapes: false,
            dashed_shapes: false,
            shadow_shapes: false,
            text_font_size: 20.0,
            draft_pin: None,
            selected_annotation: None,
            dragging_annotation: None,
            dragging_handle: None,
            pending_text: None,
            crop_mode: false,
            crop_drag_start: None,
            crop_rect: None,
            color_pick_mode: false,
            color_format: ColorFormat::Hex,
            prev_shift_down: false,
            pending_auto_redact: false,
            beautify_opts: BeautifyOptions::default(),
            watermark_opts: opts.default_watermark,
            raw_before_beautify: None,
            compare_mode: false,
            pre_compare_opacity: 1.0,
            drag_move: None,
            menu_rx: None,
            menu_open: Arc::new(AtomicBool::new(false)),
            on_copy_image: opts.on_copy_image,
            on_copy_text: opts.on_copy_text,
            on_save_image: opts.on_save_image,
            on_save_as: opts.on_save_as,
        }
    }

    fn hwnd(&self) -> Option<HWND> {
        (self.hwnd_raw != 0).then_some(HWND(self.hwnd_raw as *mut c_void))
    }

    pub fn group(&self) -> u8 {
        self.pin_group.load(Ordering::Relaxed)
    }

    pub fn snapshot_for_restore(&self) -> (CapturedImage, Option<(i32, i32)>, Option<String>, u8) {
        let mut live_pos = self.initial_screen_pos;
        if let Some(h) = self.hwnd() {
            let mut rc = RECT::default();
            if unsafe { GetWindowRect(h, &mut rc).is_ok() } {
                live_pos = Some((rc.left, rc.top));
            }
        }
        (
            (*self.image).clone(),
            live_pos,
            self.note_text.clone(),
            self.group(),
        )
    }

    pub fn wants_close(&self) -> bool {
        self.wants_close
    }

    pub fn is_group_hidden(&self) -> bool {
        self.group_hidden
    }

    pub fn set_group_hidden(&mut self, hidden: bool) {
        self.group_hidden = hidden;
        if let Some(h) = self.hwnd() {
            unsafe {
                let _ = ShowWindowAsync(h, if hidden { SW_HIDE } else { SW_SHOWNOACTIVATE });
            }
        }
    }

    pub fn take_toggle_group_request(&mut self) -> Option<u8> {
        self.pending_group_toggle.take()
    }

    pub fn close_window(&self) {
        if let Some(h) = self.hwnd() {
            unsafe {
                let _ = ShowWindowAsync(h, SW_HIDE);
            }
        }
    }

    fn request_close(&mut self, ctx: &egui::Context) {
        if self.menu_open.load(Ordering::Acquire) {
            close_active_pin_menu();
        }
        if self.hosted_mode {
            self.wants_close = true;
            self.close_window();
        }
        ctx.send_viewport_cmd(ViewportCommand::Close);
    }

    fn ensure_texture(&mut self, ctx: &egui::Context) -> TextureHandle {
        if let Some(tex) = &self.texture {
            return tex.clone();
        }
        let rgba = self.image.to_rgba();
        let color_img = ColorImage::from_rgba_unmultiplied(
            [self.image.width as usize, self.image.height as usize],
            &rgba,
        );
        let tex_name = format!("pin_image_{}", self.pin_id);
        let tex = ctx.load_texture(tex_name, color_img, TextureOptions::LINEAR);
        self.texture = Some(tex.clone());
        tex
    }

    fn show_toast(&mut self, msg: impl Into<String>) {
        self.toast = Some(Toast {
            message: msg.into(),
            expires_at: Instant::now() + Duration::from_millis(1600),
        });
    }

    fn trigger_ocr(&mut self, ctx: &egui::Context) {
        let Some(engine) = self.ocr_engine.clone() else {
            self.ocr_state = PinOcrState::Error("OCR 引擎未配置".into());
            return;
        };

        let img = (*self.image).clone();
        let (tx, rx) = mpsc::channel();
        let ctx_repaint = ctx.clone();
        self.ocr_rx = Some(rx);
        self.ocr_state = PinOcrState::Running;
        self.selected_span = SelectedOcrSpan::default();

        thread::spawn(move || {
            let res = engine.recognize(&img).map_err(|e| e.to_string());
            let _ = tx.send(res);
            ctx_repaint.request_repaint();
        });
    }

    fn poll_ocr(&mut self, ctx: &egui::Context) {
        let Some(rx) = &self.ocr_rx else {
            return;
        };
        if let Ok(res) = rx.try_recv() {
            self.ocr_rx = None;
            match res {
                Ok(ocr_res) => {
                    let count = ocr_res.lines.len();
                    let tr_text = ocr_res.text.clone();
                    let pending_redact = self.pending_auto_redact;
                    self.pending_auto_redact = false;
                    let redact_hits = if pending_redact {
                        self.apply_auto_redact(&ocr_res)
                    } else {
                        0
                    };
                    self.ocr_editable_text = tr_text.clone();
                    self.ocr_state = PinOcrState::Ready(ocr_res);
                    if pending_redact {
                        self.show_toast(if redact_hits > 0 {
                            format!("已自动打码 {redact_hits} 处敏感信息")
                        } else {
                            "未检测到敏感信息".to_string()
                        });
                    } else if count > 0 {
                        self.show_toast(format!("OCR 识别完成（{count} 行）"));
                    }
                    if self.auto_inline_after_ocr {
                        self.auto_inline_after_ocr = false;
                        self.auto_translate_after_ocr = false;
                        self.trigger_inline_translate(ctx);
                    } else if self.auto_translate_after_ocr {
                        self.auto_translate_after_ocr = false;
                        if !tr_text.trim().is_empty() {
                            self.trigger_translate(ctx, tr_text);
                        } else {
                            self.translate_state =
                                PinTranslateState::Error("未识别到可翻译的文字".into());
                        }
                    }
                }
                Err(msg) => {
                    self.auto_translate_after_ocr = false;
                    self.auto_inline_after_ocr = false;
                    self.pending_auto_redact = false;
                    self.show_toast(format!("OCR 失败: {msg}"));
                    self.ocr_state = PinOcrState::Error(msg);
                }
            }
        }
    }

    fn open_or_toggle_ocr_panel(&mut self, ctx: &egui::Context) {
        match &self.ocr_state {
            PinOcrState::Ready(_) | PinOcrState::Running => {
                self.show_ocr_panel = !self.show_ocr_panel;
                if self.show_ocr_panel {
                    self.show_translate_panel = false;
                }
            }
            PinOcrState::Idle | PinOcrState::Error(_) => {
                self.show_ocr_panel = true;
                self.show_translate_panel = false;
                self.trigger_ocr(ctx);
            }
        }
    }

    fn trigger_translate(&mut self, ctx: &egui::Context, text: String) {
        if self.on_translate_stream.is_none() && self.on_translate_text.is_none() {
            self.translate_state =
                PinTranslateState::Error("未配置翻译接口，请在「设置 -> OCR 与翻译」中填写".into());
            self.show_translate_panel = true;
            self.show_ocr_panel = false;
            return;
        }
        if text.trim().is_empty() {
            return;
        }
        let stream_cb = self.on_translate_stream.clone();
        let fallback_cb = self.on_translate_text.clone();
        let (tx, rx) = mpsc::channel();
        let ctx_repaint = ctx.clone();
        self.translate_rx = Some(rx);
        self.translate_state = PinTranslateState::Running(String::new());
        self.show_translate_panel = true;
        self.show_ocr_panel = false;
        thread::spawn(move || {
            if let Some(cb) = stream_cb {
                let mut on_delta = |piece: &str| {
                    if !piece.is_empty() {
                        let _ = tx.send(PinTranslateMsg::Delta(piece.to_string()));
                        ctx_repaint.request_repaint();
                    }
                };
                match cb(&text, &mut on_delta) {
                    Ok(full) => {
                        let _ = tx.send(PinTranslateMsg::Done(full));
                    }
                    Err(e) => {
                        let _ = tx.send(PinTranslateMsg::Err(e.to_string()));
                    }
                }
            } else if let Some(cb) = fallback_cb {
                match cb(&text) {
                    Ok(full) => {
                        let _ = tx.send(PinTranslateMsg::Done(full));
                    }
                    Err(e) => {
                        let _ = tx.send(PinTranslateMsg::Err(e.to_string()));
                    }
                }
            }
            ctx_repaint.request_repaint();
        });
    }

    fn apply_auto_redact(&mut self, ocr_res: &OcrResult) -> usize {
        let hits = detect_sensitive_boxes(ocr_res);
        if hits.is_empty() {
            return 0;
        }
        let items: Vec<AnnotationItem> = hits
            .iter()
            .map(|hit| AnnotationItem {
                color: RgbaColor::PALETTE[0],
                stroke_px: 3.0,
                dashed: false,
                shadow: false,
                shape: AnnotationShape::Mosaic {
                    rect: hit.rect,
                    block_size: 10,
                },
            })
            .collect();
        let next = render_annotations(&self.image, &items);
        self.image = Arc::new(next);
        self.texture = None;
        self.effect_preview = None;
        hits.len()
    }

    fn trigger_auto_redact_auto(&mut self, ctx: &egui::Context) {
        if let PinOcrState::Ready(res) = &self.ocr_state {
            let cloned = res.clone();
            let count = self.apply_auto_redact(&cloned);
            self.show_toast(if count > 0 {
                format!("已自动打码 {count} 处敏感信息")
            } else {
                "未检测到敏感信息".to_string()
            });
            return;
        }
        self.pending_auto_redact = true;
        self.show_toast("正在扫描并打码敏感信息...");
        if !matches!(self.ocr_state, PinOcrState::Running) {
            self.trigger_ocr(ctx);
        }
    }

    fn apply_surface_effects(&mut self, ctx: &egui::Context, toast: &str) {
        self.view.collapsed = false;
        if !self.beautify_opts.enabled && !self.watermark_opts.enabled {
            if let Some(raw) = self.raw_before_beautify.take() {
                self.view.base_width = raw.width.max(1);
                self.view.base_height = raw.height.max(1);
                self.image = raw;
                self.texture = None;
                self.effect_preview = None;
                self.reset_ocr_and_translate_state();
                self.sync_window_size(ctx);
            }
            self.show_toast(toast);
            return;
        }
        let base = self
            .raw_before_beautify
            .get_or_insert_with(|| Arc::clone(&self.image))
            .as_ref()
            .clone();
        let mut next = if self.beautify_opts.enabled {
            beautify_image(&base, &self.beautify_opts)
        } else {
            base
        };
        if self.watermark_opts.enabled {
            next = apply_watermark(&next, &self.watermark_opts);
        }
        self.view.base_width = next.width.max(1);
        self.view.base_height = next.height.max(1);
        self.image = Arc::new(next);
        self.texture = None;
        self.effect_preview = None;
        self.reset_ocr_and_translate_state();
        self.sync_window_size(ctx);
        self.show_toast(toast);
    }

    fn toggle_beautify(&mut self, ctx: &egui::Context) {
        self.beautify_opts.enabled = !self.beautify_opts.enabled;
        let msg = if self.beautify_opts.enabled {
            "已套用美化渐变卡片（再次点击可还原）"
        } else {
            "已取消美化套壳"
        };
        self.apply_surface_effects(ctx, msg);
    }

    fn toggle_watermark(&mut self, ctx: &egui::Context) {
        self.watermark_opts.enabled = !self.watermark_opts.enabled;
        let msg = if self.watermark_opts.enabled {
            "已添加自定义文字水印（再次点击可还原）"
        } else {
            "已移除文字水印"
        };
        self.apply_surface_effects(ctx, msg);
    }

    fn toggle_compare_mode(&mut self, ctx: &egui::Context) {
        if self.compare_mode {
            self.compare_mode = false;
            self.view.opacity = self.pre_compare_opacity.clamp(0.15, 1.0);
            self.sync_native_attrs(ctx);
            self.show_toast(format!(
                "已退出叠图对比 · 透明度 {:.0}%",
                self.view.opacity * 100.0
            ));
        } else {
            self.pre_compare_opacity = self.view.opacity;
            self.compare_mode = true;
            self.view.opacity = 0.5;
            self.sync_native_attrs(ctx);
            self.show_toast("已开启 50% 叠图对比（按 D 还原）");
        }
    }

    fn begin_magnetic_drag(&mut self) -> bool {
        let Some(hwnd) = self.hwnd() else {
            return false;
        };
        unsafe {
            let mut cur = POINT::default();
            let mut wr = RECT::default();
            if GetCursorPos(&mut cur).is_err() || GetWindowRect(hwnd, &mut wr).is_err() {
                return false;
            }
            let sibling_rects = collect_sibling_pin_rects(hwnd);
            self.drag_move = Some(DragMoveState {
                start_cursor: (cur.x, cur.y),
                start_win_pos: (wr.left, wr.top),
                win_size: ((wr.right - wr.left).max(1), (wr.bottom - wr.top).max(1)),
                sibling_rects,
            });
            true
        }
    }

    fn update_magnetic_drag(&self, disable_snap: bool) {
        let (Some(hwnd), Some(drag)) = (self.hwnd(), &self.drag_move) else {
            return;
        };
        unsafe {
            let mut cur = POINT::default();
            if GetCursorPos(&mut cur).is_err() {
                return;
            }
            let proposed = (
                drag.start_win_pos.0 + (cur.x - drag.start_cursor.0),
                drag.start_win_pos.1 + (cur.y - drag.start_cursor.1),
            );
            let final_pos = if disable_snap {
                proposed
            } else {
                let work = monitor_work_rect_at(cur);
                snap_pin_window_pos(proposed, drag.win_size, work, &drag.sibling_rects, 10)
            };
            let _ = SetWindowPos(
                hwnd,
                None,
                final_pos.0,
                final_pos.1,
                0,
                0,
                SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
            );
        }
    }

    fn trigger_translate_auto(&mut self, ctx: &egui::Context) {
        if let PinOcrState::Ready(res) = &self.ocr_state {
            let text = if self.selected_span.text.trim().is_empty() {
                res.text.clone()
            } else {
                self.selected_span.text.clone()
            };
            if text.trim().is_empty() {
                self.show_toast("未检测到可翻译的文字");
                return;
            }
            self.trigger_translate(ctx, text);
            return;
        }
        self.auto_translate_after_ocr = true;
        self.show_translate_panel = true;
        self.show_ocr_panel = false;
        self.translate_state = PinTranslateState::Running(String::new());
        if !matches!(self.ocr_state, PinOcrState::Running) {
            self.trigger_ocr(ctx);
        }
    }

    fn trigger_inline_translate_auto(&mut self, ctx: &egui::Context) {
        if matches!(self.ocr_state, PinOcrState::Ready(_)) {
            self.trigger_inline_translate(ctx);
            return;
        }
        self.auto_inline_after_ocr = true;
        self.show_toast("正在识别文字并生成原位译文...");
        if !matches!(self.ocr_state, PinOcrState::Running) {
            self.trigger_ocr(ctx);
        }
    }

    fn poll_translate(&mut self) {
        if let Some(rx) = self.translate_rx.take() {
            let mut finished = false;
            while let Ok(msg) = rx.try_recv() {
                match msg {
                    PinTranslateMsg::Delta(piece) => {
                        if let PinTranslateState::Running(buf) = &mut self.translate_state {
                            buf.push_str(&piece);
                        } else {
                            self.translate_state = PinTranslateState::Running(piece);
                        }
                    }
                    PinTranslateMsg::Done(full) => {
                        self.translate_state = PinTranslateState::Ready(full);
                        finished = true;
                        break;
                    }
                    PinTranslateMsg::Err(e) => {
                        self.translate_state = PinTranslateState::Error(e);
                        finished = true;
                        break;
                    }
                }
            }
            if !finished {
                self.translate_rx = Some(rx);
            }
        }
        if let Some(rx) = self.inline_tr_rx.take() {
            let mut finished = false;
            while let Ok(ev) = rx.try_recv() {
                match ev {
                    InlineTranslateEvent::Patch {
                        updates,
                        done_blocks,
                        total_blocks,
                    } => {
                        for (idx, tr) in updates {
                            if let Some(blk) = self.inline_translations.get_mut(idx) {
                                blk.translated_text = tr;
                            }
                        }
                        self.inline_tr_done = done_blocks;
                        self.inline_tr_total = total_blocks;
                        self.inline_translate_overlay = true;
                    }
                    InlineTranslateEvent::Finished(blocks) => {
                        self.inline_translations = blocks;
                        self.inline_tr_running = false;
                        self.inline_tr_done = self.inline_translations.len();
                        self.inline_tr_total = self.inline_translations.len();
                        self.inline_translate_overlay = !self.inline_translations.is_empty();
                        if self.inline_translate_overlay {
                            self.show_translate_panel = false;
                            self.show_ocr_panel = false;
                            self.show_toast("原位译文已就绪（悬停顶部或右键可切换）");
                        }
                        finished = true;
                        break;
                    }
                    InlineTranslateEvent::Error(err) => {
                        self.inline_tr_running = false;
                        self.inline_translate_overlay = false;
                        self.show_toast(format!("原位翻译失败: {err}"));
                        finished = true;
                        break;
                    }
                }
            }
            if !finished {
                self.inline_tr_rx = Some(rx);
            }
        }
    }

    fn trigger_inline_translate(&mut self, ctx: &egui::Context) {
        if !self.inline_translations.is_empty() && !self.inline_tr_running {
            self.inline_translate_overlay = !self.inline_translate_overlay;
            if self.inline_translate_overlay {
                self.show_translate_panel = false;
                self.show_ocr_panel = false;
            }
            return;
        }
        if self.on_translate_stream.is_none() && self.on_translate_text.is_none() {
            self.show_toast("未配置翻译接口，请在「设置 -> OCR 与翻译」中填写");
            return;
        }
        let PinOcrState::Ready(res) = &self.ocr_state else {
            self.show_toast("请先等待或执行 OCR 识别");
            return;
        };
        let blocks = group_ocr_lines_into_blocks(&res.lines, &self.image);
        if blocks.is_empty() {
            self.show_toast("未检测到可翻译的文本块");
            return;
        }
        let stream_cb = self.on_translate_stream.clone();
        let fallback_cb = self.on_translate_text.clone();
        let (tx, rx) = mpsc::channel();
        let ctx_repaint = ctx.clone();
        self.inline_tr_done = 0;
        self.inline_tr_total = blocks.len();
        self.inline_translations = blocks.clone();
        self.inline_tr_rx = Some(rx);
        self.inline_tr_running = true;
        self.inline_translate_overlay = true;
        self.show_translate_panel = false;
        self.show_ocr_panel = false;
        thread::spawn(move || {
            translate_blocks_streaming(stream_cb.as_ref(), fallback_cb.as_ref(), blocks, |ev| {
                let _ = tx.send(ev);
                ctx_repaint.request_repaint();
            });
            ctx_repaint.request_repaint();
        });
    }

    fn sync_window_size(&self, ctx: &egui::Context) {
        let (pw, ph) = self.view.window_size_px();
        if let Some(hwnd) = self.hwnd() {
            unsafe {
                let _ = SetWindowPos(
                    hwnd,
                    None,
                    0,
                    0,
                    pw as i32,
                    ph as i32,
                    SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE,
                );
            }
        } else {
            let ppp = ctx.pixels_per_point().max(0.5);
            ctx.send_viewport_cmd(ViewportCommand::InnerSize(Vec2::new(
                pw as f32 / ppp,
                ph as f32 / ppp,
            )));
        }
    }

    fn sync_native_attrs(&self, ctx: &egui::Context) {
        ctx.send_viewport_cmd(ViewportCommand::MousePassthrough(self.view.click_through));
        if let Some(hwnd) = self.hwnd() {
            apply_native_hwnd_attrs(hwnd, self.view.opacity, self.view.click_through);
        }
    }

    fn toggle_topmost(&mut self, ctx: &egui::Context) {
        self.view.always_on_top = !self.view.always_on_top;
        let level = if self.view.always_on_top {
            WindowLevel::AlwaysOnTop
        } else {
            WindowLevel::Normal
        };
        ctx.send_viewport_cmd(ViewportCommand::WindowLevel(level));
        self.show_toast(if self.view.always_on_top {
            "已开启置顶"
        } else {
            "已取消置顶"
        });
    }

    fn set_click_through(&mut self, ctx: &egui::Context, enabled: bool) {
        self.view.click_through = enabled;
        self.sync_native_attrs(ctx);
        self.show_toast(if enabled {
            "已开启鼠标穿透（Ctrl+Alt+X 解锁）"
        } else {
            "已解除鼠标穿透"
        });
    }

    fn has_active_inline_translations(&self) -> bool {
        self.inline_translate_overlay
            && self
                .inline_translations
                .iter()
                .any(|b| !b.translated_text.trim().is_empty())
    }

    fn export_image(&self) -> Cow<'_, CapturedImage> {
        if self.has_active_inline_translations() {
            Cow::Owned(bake_inline_translations_into_image(
                &self.image,
                &self.inline_translations,
            ))
        } else {
            Cow::Borrowed(&self.image)
        }
    }

    fn copy_image_action(&mut self) {
        let img = self.export_image();
        match (self.on_copy_image)(&img) {
            Ok(()) => {
                if self.has_active_inline_translations() {
                    self.show_toast("已复制原位译文图片到剪贴板");
                } else {
                    self.show_toast("已复制贴图到剪贴板");
                }
            }
            Err(e) => self.show_toast(format!("复制失败: {e}")),
        }
    }

    fn copy_text_action(&mut self, text: &str) {
        if text.is_empty() {
            return;
        }
        match (self.on_copy_text)(text) {
            Ok(()) => self.show_toast(format!("已复制 {} 字", text.chars().count())),
            Err(e) => self.show_toast(format!("复制文字失败: {e}")),
        }
    }

    fn save_image_action(&mut self) {
        let img = self.export_image();
        if let Some(save_as) = &self.on_save_as {
            match save_as(&img) {
                Ok(Some(path)) => {
                    self.show_toast(format!(
                        "已保存 {}",
                        path.file_name().and_then(|s| s.to_str()).unwrap_or("图片")
                    ));
                }
                Ok(None) => {}
                Err(e) => self.show_toast(format!("保存失败: {e}")),
            }
            return;
        }
        match (self.on_save_image)(&img) {
            Ok(path) => self.show_toast(format!(
                "已保存 {}",
                path.file_name().and_then(|s| s.to_str()).unwrap_or("PNG")
            )),
            Err(e) => self.show_toast(format!("保存失败: {e}")),
        }
    }

    fn reset_ocr_and_translate_state(&mut self) {
        self.pending_auto_redact = false;
        self.ocr_state = PinOcrState::Idle;
        self.ocr_rx = None;
        self.show_ocr_panel = false;
        self.ocr_editable_text.clear();
        self.auto_translate_after_ocr = false;
        self.auto_inline_after_ocr = false;
        self.selected_span = SelectedOcrSpan::default();
        self.inline_translate_overlay = false;
        self.inline_translations.clear();
        self.inline_tr_rx = None;
        self.inline_tr_running = false;
        self.inline_tr_done = 0;
        self.inline_tr_total = 0;
    }

    fn apply_image_transform(&mut self, ctx: &egui::Context, next: CapturedImage, toast: &str) {
        self.view.base_width = next.width.max(1);
        self.view.base_height = next.height.max(1);
        self.image = Arc::new(next);
        self.raw_before_beautify = None;
        self.beautify_opts.enabled = false;
        self.watermark_opts.enabled = false;
        self.texture = None;
        self.effect_preview = None;
        self.reset_ocr_and_translate_state();
        self.sync_window_size(ctx);
        self.show_toast(toast);
    }

    fn toggle_collapsed(&mut self, ctx: &egui::Context) {
        self.view.collapsed = !self.view.collapsed;
        if self.view.collapsed {
            self.annotating = false;
        }
        self.sync_window_size(ctx);
        self.show_toast(if self.view.collapsed {
            "已收起为缩略图（双击或按 M 展开）"
        } else {
            "已恢复贴图"
        });
    }

    fn handle_shortcuts(&mut self, ctx: &egui::Context) {
        if self.pending_text.is_some() || self.editing_note {
            return;
        }
        if ctx.egui_wants_keyboard_input() {
            if ctx.input(|i| i.key_pressed(Key::Escape)) && self.show_ocr_panel {
                self.show_ocr_panel = false;
            }
            return;
        }
        let (
            esc,
            enter,
            del,
            back,
            key_c,
            key_d,
            key_e,
            key_h,
            key_m,
            key_r,
            key_s,
            key_t,
            key_v,
            key_y,
            key_z,
            key_1,
            ctrl,
            shift,
        ) = ctx.input(|i| {
            (
                i.key_pressed(Key::Escape),
                i.key_pressed(Key::Enter),
                i.key_pressed(Key::Delete),
                i.key_pressed(Key::Backspace),
                i.key_pressed(Key::C),
                i.key_pressed(Key::D),
                i.key_pressed(Key::E),
                i.key_pressed(Key::H),
                i.key_pressed(Key::M),
                i.key_pressed(Key::R),
                i.key_pressed(Key::S),
                i.key_pressed(Key::T),
                i.key_pressed(Key::V),
                i.key_pressed(Key::Y),
                i.key_pressed(Key::Z),
                i.key_pressed(Key::Num1),
                i.modifiers.ctrl,
                i.modifiers.shift,
            )
        });

        if esc {
            if self.crop_mode {
                self.crop_mode = false;
                self.crop_drag_start = None;
                self.crop_rect = None;
                self.show_toast("已取消裁剪");
                return;
            }
            if self.color_pick_mode {
                self.color_pick_mode = false;
                self.show_toast("已退出取色模式");
                return;
            }
            if self.annotating {
                if self.selected_annotation.take().is_some() {
                    self.dragging_annotation = None;
                    self.dragging_handle = None;
                    return;
                }
                self.annotating = false;
                self.annotations.clear();
                self.draft_pin = None;
                self.dragging_annotation = None;
                self.dragging_handle = None;
                self.effect_preview = None;
                self.show_toast("已取消二次标注");
                return;
            }
            self.request_close(ctx);
            return;
        }
        if self.crop_mode && enter {
            if let Some(cr) = self.crop_rect.take() {
                if let Ok(cropped) = self.image.crop(cr) {
                    self.crop_mode = false;
                    self.crop_drag_start = None;
                    self.apply_image_transform(ctx, cropped, "已完成贴图裁剪");
                }
            }
            return;
        }
        if self.annotating && (del || back) {
            if let Some(idx) = self.selected_annotation.take() {
                self.annotations.remove_at(idx);
                self.dragging_annotation = None;
                self.dragging_handle = None;
                return;
            }
        }
        if self.annotating && ctrl && key_z && !shift {
            self.annotations.undo();
            self.selected_annotation = None;
            return;
        }
        if self.annotating && ctrl && (key_y || (key_z && shift)) {
            self.annotations.redo();
            self.selected_annotation = None;
            return;
        }
        if ctrl && shift && key_c {
            let full = match &self.ocr_state {
                PinOcrState::Ready(res) => res.text.clone(),
                _ => String::new(),
            };
            if !full.is_empty() {
                self.copy_text_action(&full);
            }
            return;
        }
        if ctrl && key_c {
            if !self.selected_span.text.is_empty() {
                let txt = self.selected_span.text.clone();
                self.copy_text_action(&txt);
            } else {
                self.copy_image_action();
            }
            return;
        }
        if ctrl && key_s {
            self.save_image_action();
            return;
        }
        if self.annotating || self.crop_mode {
            return;
        }
        if key_c && !ctrl && self.color_pick_mode {
            if let Some(pos) = ctx.input(|i| i.pointer.hover_pos()) {
                let vw = ctx.content_rect().width().max(1.0);
                let vh = ctx.content_rect().height().max(1.0);
                let px = ((pos.x / vw) * self.image.width as f32)
                    .floor()
                    .clamp(0.0, self.image.width.saturating_sub(1) as f32)
                    as u32;
                let py = ((pos.y / vh) * self.image.height as f32)
                    .floor()
                    .clamp(0.0, self.image.height.saturating_sub(1) as f32)
                    as u32;
                if let Some(val) = format_pixel_color(&self.image, px, py, self.color_format) {
                    self.copy_text_action(&val);
                }
            }
            return;
        }
        if key_d && !ctrl && !self.view.collapsed {
            self.toggle_compare_mode(ctx);
            return;
        }
        if key_e && !ctrl {
            if !self.view.collapsed {
                self.annotating = true;
                self.show_toast("已进入二次标注模式");
            }
            return;
        }
        if key_m && !ctrl {
            self.toggle_collapsed(ctx);
            return;
        }
        if key_r && !ctrl && !self.view.collapsed {
            let rot = self.image.rotate_90_cw();
            self.apply_image_transform(ctx, rot, "已顺时针旋转 90°");
            return;
        }
        if key_h && !ctrl && !self.view.collapsed {
            let flipped = self.image.flip_horizontal();
            self.apply_image_transform(ctx, flipped, "已水平翻转");
            return;
        }
        if key_v && !ctrl && !self.view.collapsed {
            let flipped = self.image.flip_vertical();
            self.apply_image_transform(ctx, flipped, "已垂直翻转");
            return;
        }
        if key_t && !ctrl {
            self.open_or_toggle_ocr_panel(ctx);
            return;
        }
        if key_1 && !ctrl {
            self.compare_mode = false;
            self.view.collapsed = false;
            self.view.reset_view();
            self.sync_window_size(ctx);
            self.sync_native_attrs(ctx);
            self.show_toast("已重置 100%");
        }
    }

    pub fn run_ui(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx().clone();
        if self.auto_ocr_pending {
            self.auto_ocr_pending = false;
            if matches!(self.ocr_state, PinOcrState::Idle) {
                self.trigger_ocr(&ctx);
            }
        }
        if self.hosted_mode && self.hwnd_raw == 0 {
            if let Some(title) = &self.window_title {
                if let Some(h) = find_own_window_by_title(title) {
                    self.hwnd_raw = h.0 as isize;
                    theme::disable_window_transitions(h);
                    theme::apply_pin_shadow(h);
                    self.last_dpi_scale = theme::window_dpi_scale(h);
                    if let Some((x, y)) = self.initial_screen_pos {
                        let (pw, ph) = self.view.window_size_px();
                        unsafe {
                            let _ = SetWindowPos(
                                h,
                                Some(HWND_TOPMOST),
                                x,
                                y,
                                pw as i32,
                                ph as i32,
                                SWP_NOACTIVATE,
                            );
                        }
                    }
                    if self.group_hidden {
                        self.set_group_hidden(true);
                    }
                }
            }
        }

        self.poll_ocr(&ctx);
        self.poll_translate();

        if self.reveal_frames == 0 {
            self.reveal_frames = 1;
            if let Some(counter) = &self.painted_frames_ext {
                counter.store(1, Ordering::Release);
            }
            ctx.request_repaint();
        } else if self.reveal_frames == 1 {
            self.reveal_frames = 2;
            if let Some(hwnd) = self.hwnd() {
                if let Some((x, y)) = self.initial_screen_pos {
                    let (pw, ph) = self.view.window_size_px();
                    unsafe {
                        let _ = SetWindowPos(
                            hwnd,
                            Some(HWND_TOPMOST),
                            x,
                            y,
                            pw as i32,
                            ph as i32,
                            SWP_NOACTIVATE,
                        );
                    }
                }
                if !self.hosted_mode {
                    theme::set_window_cloaked(hwnd, false);
                }
            }
            if let Some(evt) = self.ready_event_name.take() {
                signal_ready_event(&evt);
            }
            if let Some(counter) = &self.painted_frames_ext {
                counter.store(2, Ordering::Release);
            }
        }

        if let Some(hwnd) = self.hwnd() {
            let cur_dpi = theme::window_dpi_scale(hwnd);
            if (cur_dpi - self.last_dpi_scale).abs() > 0.05 && !self.view.collapsed {
                self.last_dpi_scale = cur_dpi;
                self.sync_window_size(&ctx);
            }
        }

        if self.view.click_through {
            if is_unlock_passthrough_pressed() {
                self.set_click_through(&ctx, false);
            } else {
                ctx.request_repaint_after(Duration::from_millis(120));
            }
        }

        self.handle_shortcuts(&ctx);

        let tex = self.ensure_texture(&ctx);
        let viewport_rect = ui.max_rect();
        let bg_resp = ui.interact(
            viewport_rect,
            ui.scope_id().with("pin_canvas"),
            Sense::click_and_drag(),
        );

        let painter = ui.painter();
        painter.image(
            tex.id(),
            viewport_rect,
            EguiRect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)),
            Color32::WHITE,
        );
        let edge_stroke = if bg_resp.hovered() && !self.view.click_through {
            theme::ACCENT_RING
        } else {
            Color32::from_rgba_unmultiplied(0, 0, 0, 38)
        };
        painter.rect_stroke(
            viewport_rect,
            CornerRadius::ZERO,
            Stroke::new(1.0, edge_stroke),
            StrokeKind::Inside,
        );

        let vw = viewport_rect.width().max(1.0);
        let vh = viewport_rect.height().max(1.0);
        let sx = vw / self.view.base_width as f32;
        let sy = vh / self.view.base_height as f32;

        let ptr_logical = ctx.input(|i| i.pointer.hover_pos());
        let ptr_img = ptr_logical.map(|p| {
            (
                ((p.x - viewport_rect.left()) / sx).clamp(0.0, self.view.base_width as f32),
                ((p.y - viewport_rect.top()) / sy).clamp(0.0, self.view.base_height as f32),
            )
        });

        let (shift_down, alt_down, ctrl_down, scroll_y) = ctx.input(|i| {
            (
                i.modifiers.shift,
                i.modifiers.alt,
                i.modifiers.ctrl,
                i.smooth_scroll_delta.y,
            )
        });
        let picker_active = self.color_pick_mode
            || (alt_down && !self.annotating && !self.crop_mode && !self.view.collapsed);
        if picker_active && shift_down && !self.prev_shift_down {
            self.color_format = self.color_format.next();
            self.show_toast(format!("取色格式: {}", self.color_format.label()));
        }
        self.prev_shift_down = shift_down;

        if !self.menu_open.load(Ordering::Acquire)
            && !self.annotating
            && !self.crop_mode
            && !self.view.collapsed
            && scroll_y.abs() > 0.1
        {
            let steps = scroll_y / 40.0;
            if ctrl_down {
                let op = self.view.adjust_opacity(steps);
                self.sync_native_attrs(&ctx);
                self.show_toast(format!("透明度 {:.0}%", op * 100.0));
            } else {
                let sc = self.view.adjust_scale(steps);
                self.sync_window_size(&ctx);
                self.show_toast(format!("缩放 {:.0}%", sc * 100.0));
            }
        }

        let mut hovered_ocr_line = None;
        if self.view.show_ocr_boxes {
            if let PinOcrState::Ready(res) = &self.ocr_state {
                if let Some(pt) = ptr_img {
                    if point_hits_ocr_text(&res.lines, pt) {
                        for (idx, line) in res.lines.iter().enumerate() {
                            let pad = 2.0_f32;
                            if pt.0 >= line.rect.x - pad
                                && pt.0 <= line.rect.x + line.rect.width + pad
                                && pt.1 >= line.rect.y - pad
                                && pt.1 <= line.rect.y + line.rect.height + pad
                            {
                                hovered_ocr_line = Some(idx);
                                break;
                            }
                        }
                    }
                }
            }
        }

        let mut eraser_hover_idx: Option<usize> = None;
        let mut eraser_reticle_pos: Option<Pos2> = None;

        if self.view.collapsed {
            if bg_resp.drag_started_by(egui::PointerButton::Primary) {
                if !self.begin_magnetic_drag() {
                    ctx.send_viewport_cmd(ViewportCommand::StartDrag);
                }
            } else if bg_resp.dragged_by(egui::PointerButton::Primary) && self.drag_move.is_some() {
                self.update_magnetic_drag(alt_down);
            } else if bg_resp.drag_stopped() {
                self.drag_move = None;
            } else if bg_resp.double_clicked() || bg_resp.middle_clicked() {
                self.toggle_collapsed(&ctx);
                return;
            }
            painter.rect_filled(
                EguiRect::from_min_max(
                    Pos2::new(viewport_rect.left(), viewport_rect.bottom() - 22.0),
                    viewport_rect.max,
                ),
                CornerRadius::ZERO,
                theme::HUD_DARK_BG,
            );
            painter.text(
                Pos2::new(viewport_rect.center().x, viewport_rect.bottom() - 11.0),
                Align2::CENTER_CENTER,
                "双击展开 (M)",
                FontId::proportional(10.5),
                Color32::WHITE,
            );
            ctx.set_cursor_icon(CursorIcon::Grab);
        } else if self.crop_mode {
            let bounds_w = self.view.base_width as f32;
            let bounds_h = self.view.base_height as f32;
            ctx.set_cursor_icon(CursorIcon::Crosshair);
            if let Some(pt_img) = ptr_img {
                if !ctx.is_pointer_over_egui()
                    && bg_resp.drag_started_by(egui::PointerButton::Primary)
                {
                    self.crop_drag_start = Some(pt_img);
                    self.crop_rect = None;
                }
                if let Some(start) = self.crop_drag_start {
                    self.crop_rect = normalize_drag_rect(start, pt_img, bounds_w, bounds_h);
                    if bg_resp.drag_stopped() {
                        self.crop_drag_start = None;
                    }
                }
            }
            if let Some(cr) = self.crop_rect {
                let r_egui = EguiRect::from_min_max(
                    Pos2::new(
                        viewport_rect.left() + cr.x as f32 * sx,
                        viewport_rect.top() + cr.y as f32 * sy,
                    ),
                    Pos2::new(
                        viewport_rect.left() + cr.right() as f32 * sx,
                        viewport_rect.top() + cr.bottom() as f32 * sy,
                    ),
                );
                let dim = Color32::from_rgba_unmultiplied(0, 0, 0, 130);
                painter.rect_filled(
                    EguiRect::from_min_max(
                        viewport_rect.min,
                        Pos2::new(viewport_rect.right(), r_egui.top()),
                    ),
                    CornerRadius::ZERO,
                    dim,
                );
                painter.rect_filled(
                    EguiRect::from_min_max(
                        Pos2::new(viewport_rect.left(), r_egui.bottom()),
                        viewport_rect.max,
                    ),
                    CornerRadius::ZERO,
                    dim,
                );
                painter.rect_filled(
                    EguiRect::from_min_max(
                        Pos2::new(viewport_rect.left(), r_egui.top()),
                        Pos2::new(r_egui.left(), r_egui.bottom()),
                    ),
                    CornerRadius::ZERO,
                    dim,
                );
                painter.rect_filled(
                    EguiRect::from_min_max(
                        Pos2::new(r_egui.right(), r_egui.top()),
                        Pos2::new(viewport_rect.right(), r_egui.bottom()),
                    ),
                    CornerRadius::ZERO,
                    dim,
                );
                painter.rect_stroke(
                    r_egui,
                    CornerRadius::ZERO,
                    Stroke::new(1.5, theme::ACCENT),
                    StrokeKind::Outside,
                );
            }
            let mut apply_crop = false;
            let mut cancel_crop = false;
            egui::Area::new(egui::Id::unique(("pin_crop_bar", self.pin_id)))
                .fixed_pos(Pos2::new(
                    viewport_rect.left() + 8.0,
                    viewport_rect.top() + 8.0,
                ))
                .order(egui::Order::Foreground)
                .show(&ctx, |ui| {
                    theme::floating_bar_frame().show(ui, |ui| {
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = 6.0;
                            let info = match self.crop_rect {
                                Some(cr) => format!("裁剪: {}×{}", cr.width, cr.height),
                                None => "拖拽框选裁剪区域".to_string(),
                            };
                            ui.label(RichText::new(info).size(12.0).color(theme::TEXT_PRIMARY));
                            if action_pill_button(
                                ui,
                                IconKind::Check,
                                "确认 (Enter)",
                                true,
                                self.crop_rect.is_some(),
                            )
                            .clicked()
                            {
                                apply_crop = true;
                            }
                            if action_pill_button(ui, IconKind::Close, "取消", false, true)
                                .clicked()
                            {
                                cancel_crop = true;
                            }
                        });
                    });
                });
            if apply_crop {
                if let Some(cr) = self.crop_rect.take() {
                    let base = self.export_image();
                    if let Ok(cropped) = base.crop(cr) {
                        self.crop_mode = false;
                        self.crop_drag_start = None;
                        self.apply_image_transform(&ctx, cropped, "已完成贴图裁剪");
                    }
                }
            } else if cancel_crop {
                self.crop_mode = false;
                self.crop_drag_start = None;
                self.crop_rect = None;
            }
        } else if self.annotating {
            let bounds = Rect::new(
                0,
                0,
                self.view.base_width as i32,
                self.view.base_height as i32,
            );
            if let Some(pt_img) = ptr_img {
                if self.active_tool == AnnotationTool::Select {
                    if let Some((idx, handle)) = self.dragging_handle {
                        self.annotations.apply_handle_live(idx, handle, pt_img);
                        ctx.set_cursor_icon(CursorIcon::Crosshair);
                        if bg_resp.drag_stopped() {
                            self.dragging_handle = None;
                        }
                    } else if let Some((idx, prev_pt)) = self.dragging_annotation {
                        let dx = pt_img.0 - prev_pt.0;
                        let dy = pt_img.1 - prev_pt.1;
                        if dx.abs() > 0.01 || dy.abs() > 0.01 {
                            self.annotations.translate_live(idx, dx, dy);
                            self.dragging_annotation = Some((idx, pt_img));
                        }
                        ctx.set_cursor_icon(CursorIcon::Move);
                        if bg_resp.drag_stopped() {
                            self.dragging_annotation = None;
                        }
                    } else if bg_resp.hovered() && !ctx.is_pointer_over_egui() {
                        let handle_hit = self.selected_annotation.and_then(|idx| {
                            self.annotations
                                .items()
                                .get(idx)
                                .and_then(|it| it.hit_test_handle(pt_img, 8.0 / sx.max(0.2)))
                                .map(|h| (idx, h))
                        });
                        let hit = self.annotations.hit_test(pt_img, 6.0 / sx.max(0.2));
                        ctx.set_cursor_icon(if handle_hit.is_some() {
                            CursorIcon::Crosshair
                        } else if hit.is_some() {
                            CursorIcon::Move
                        } else {
                            CursorIcon::Default
                        });
                        if bg_resp.double_clicked() {
                            if let Some(idx) = hit {
                                if let Some(AnnotationItem {
                                    shape:
                                        AnnotationShape::Text {
                                            pos,
                                            content,
                                            font_size,
                                        },
                                    ..
                                }) = self.annotations.items().get(idx)
                                {
                                    self.pending_text =
                                        Some((*pos, content.clone(), *font_size, true, Some(idx)));
                                }
                            }
                        } else if bg_resp.clicked() {
                            self.selected_annotation = hit;
                        } else if bg_resp.drag_started_by(egui::PointerButton::Primary) {
                            if let Some((idx, h)) = handle_hit {
                                self.selected_annotation = Some(idx);
                                self.annotations.snapshot_before_drag();
                                self.dragging_handle = Some((idx, h));
                            } else if let Some(idx) = hit {
                                self.selected_annotation = Some(idx);
                                self.annotations.snapshot_before_drag();
                                self.dragging_annotation = Some((idx, pt_img));
                            } else {
                                self.selected_annotation = None;
                            }
                        }
                    }
                } else if self.active_tool == AnnotationTool::Eraser {
                    let hit_r = 12.0 / sx.max(0.25);
                    if !ctx.is_pointer_over_egui() && bg_resp.hovered() {
                        ctx.set_cursor_icon(CursorIcon::None);
                        eraser_reticle_pos = ptr_logical;
                        eraser_hover_idx = self.annotations.hit_test(pt_img, hit_r);
                        if bg_resp.clicked() || ctx.input(|i| i.pointer.primary_down()) {
                            if let Some(idx) = eraser_hover_idx {
                                self.annotations.remove_at(idx);
                                self.selected_annotation = None;
                                eraser_hover_idx = self.annotations.hit_test(pt_img, hit_r);
                            }
                        }
                    } else {
                        ctx.set_cursor_icon(CursorIcon::Crosshair);
                    }
                } else if self.active_tool == AnnotationTool::StepNumber {
                    ctx.set_cursor_icon(CursorIcon::Crosshair);
                    if !ctx.is_pointer_over_egui() && bg_resp.clicked() {
                        let num = self.annotations.next_step_number();
                        let mut item = AnnotationItem::new(
                            self.active_color,
                            self.stroke_px,
                            AnnotationShape::StepNumber {
                                center: pt_img,
                                number: num,
                                radius: 14.0,
                            },
                        );
                        item.shadow = self.shadow_shapes;
                        self.annotations.push(item);
                    }
                } else if self.active_tool == AnnotationTool::Text {
                    ctx.set_cursor_icon(CursorIcon::Text);
                    if !ctx.is_pointer_over_egui() && bg_resp.clicked() {
                        self.pending_text =
                            Some((pt_img, String::new(), self.text_font_size, true, None));
                    }
                } else {
                    ctx.set_cursor_icon(CursorIcon::Crosshair);
                    if !ctx.is_pointer_over_egui()
                        && self.draft_pin.is_none()
                        && bg_resp.drag_started_by(egui::PointerButton::Primary)
                    {
                        self.draft_pin = Some(PinDraft {
                            tool: self.active_tool,
                            color: self.active_color,
                            stroke_px: self.stroke_px,
                            loupe_zoom: self.loupe_zoom,
                            filled: self.filled_shapes,
                            dashed: self.dashed_shapes,
                            shadow: self.shadow_shapes,
                            constrain_shift: shift_down,
                            start_img: pt_img,
                            current_img: pt_img,
                            points_img: vec![pt_img],
                        });
                    }
                }
                if let Some(d) = &mut self.draft_pin {
                    d.current_img = pt_img;
                    d.constrain_shift = shift_down;
                    if matches!(
                        d.tool,
                        AnnotationTool::Freehand | AnnotationTool::Highlighter
                    ) {
                        if let Some(last) = d.points_img.last().copied() {
                            if (pt_img.0 - last.0).powi(2) + (pt_img.1 - last.1).powi(2) >= 4.0 {
                                d.points_img.push(pt_img);
                            }
                        }
                    }
                    if bg_resp.drag_stopped() {
                        if let Some(done) = self.draft_pin.take() {
                            if let Some(item) = done.to_item(bounds) {
                                self.annotations.push(item);
                            }
                        }
                    }
                }
            }

            let draft_item = self.draft_pin.as_ref().and_then(|d| d.to_item(bounds));
            let draft_has_fx = draft_item.as_ref().is_some_and(|it| {
                matches!(
                    it.shape,
                    AnnotationShape::Mosaic { .. }
                        | AnnotationShape::Blur { .. }
                        | AnnotationShape::Loupe { .. }
                )
            });
            if self.annotations.has_pixel_effects() || draft_has_fx {
                let rev = self.annotations.revision();
                let hit =
                    !draft_has_fx && self.effect_preview.as_ref().is_some_and(|(r, _)| *r == rev);
                if !hit {
                    let mut items = self.annotations.items().to_vec();
                    if let Some(ref di) = draft_item {
                        items.push(di.clone());
                    }
                    let fx_img = render_pixel_effects_only(&self.image, &items);
                    let rgba = fx_img.to_rgba();
                    let ci = ColorImage::from_rgba_unmultiplied(
                        [fx_img.width as usize, fx_img.height as usize],
                        &rgba,
                    );
                    let fx_tex = ctx.load_texture(
                        format!("pin_fx_prev_{}", self.pin_id),
                        ci,
                        TextureOptions::LINEAR,
                    );
                    let cache_rev = if draft_has_fx { u64::MAX } else { rev };
                    self.effect_preview = Some((cache_rev, fx_tex));
                }
                if let Some((_, fx_tex)) = &self.effect_preview {
                    painter.image(
                        fx_tex.id(),
                        viewport_rect,
                        EguiRect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)),
                        Color32::WHITE,
                    );
                }
            }

            // `paint_annotation_item` assumes 1.0/ppp scaling from crop-local pixels; inverse of `sx`:
            let eff_ppp = (1.0 / sx.max(0.05)).max(0.1);
            let origin_sel = Rect::new(
                (viewport_rect.left() * eff_ppp).round() as i32,
                (viewport_rect.top() * eff_ppp).round() as i32,
                self.view.base_width as i32,
                self.view.base_height as i32,
            );
            let clipped = painter.with_clip_rect(viewport_rect);
            for (idx, item) in self.annotations.items().iter().enumerate() {
                paint_annotation_item(
                    &clipped,
                    origin_sel,
                    item,
                    eff_ppp,
                    self.selected_annotation == Some(idx),
                    false,
                );
            }
            if let Some(ref di) = draft_item {
                paint_annotation_item(&clipped, origin_sel, di, eff_ppp, false, true);
            }
            if let Some(eh_idx) = eraser_hover_idx {
                if let Some(item) = self.annotations.items().get(eh_idx) {
                    paint_eraser_target_highlight(&clipped, origin_sel, item, eff_ppp);
                }
            }
            if let Some(rpos) = eraser_reticle_pos {
                paint_eraser_reticle(painter, rpos, 12.0, eraser_hover_idx.is_some());
            }

            if let Some((pt_img, mut content, txt_fs, mut req_focus, edit_idx)) =
                self.pending_text.take()
            {
                let mut commit = false;
                let mut cancel = false;
                let pos = Pos2::new(
                    viewport_rect.left() + pt_img.0 * sx,
                    viewport_rect.top() + pt_img.1 * sy,
                );
                egui::Area::new(egui::Id::unique(("pin_inline_text", self.pin_id)))
                    .fixed_pos(pos)
                    .order(egui::Order::Foreground)
                    .show(&ctx, |ui| {
                        theme::floating_bar_frame().show(ui, |ui| {
                            ui.horizontal(|ui| {
                                ui.spacing_mut().item_spacing.x = 4.0;
                                let resp = ui.add(
                                    egui::TextEdit::singleline(&mut content)
                                        .desired_width(156.0)
                                        .hint_text("输入文字 Enter 确认"),
                                );
                                if req_focus {
                                    resp.request_focus();
                                    req_focus = false;
                                }
                                if ui.input(|i| i.key_pressed(Key::Enter)) {
                                    commit = true;
                                } else if ui.input(|i| i.key_pressed(Key::Escape)) {
                                    cancel = true;
                                }
                                if tool_icon_button_toned(
                                    ui,
                                    IconKind::Check,
                                    false,
                                    true,
                                    IconButtonTone::Success,
                                    26.0,
                                    "确认",
                                )
                                .clicked()
                                {
                                    commit = true;
                                }
                                if tool_icon_button_toned(
                                    ui,
                                    IconKind::Close,
                                    false,
                                    true,
                                    IconButtonTone::Danger,
                                    26.0,
                                    "取消",
                                )
                                .clicked()
                                {
                                    cancel = true;
                                }
                            });
                        });
                    });
                if commit {
                    let t = content.trim().to_string();
                    if !t.is_empty() {
                        if let Some(eidx) = edit_idx {
                            self.annotations.update_text(eidx, t);
                        } else {
                            let mut item = AnnotationItem::new(
                                self.active_color,
                                self.stroke_px,
                                AnnotationShape::Text {
                                    pos: pt_img,
                                    content: t,
                                    font_size: txt_fs,
                                },
                            );
                            item.shadow = self.shadow_shapes;
                            self.annotations.push(item);
                        }
                    }
                } else if !cancel {
                    self.pending_text = Some((pt_img, content, txt_fs, req_focus, edit_idx));
                }
            }

            let mut apply_ann = false;
            let mut cancel_ann = false;
            egui::Area::new(egui::Id::unique(("pin_annotate_bar", self.pin_id)))
                .fixed_pos(Pos2::new(
                    viewport_rect.left() + 6.0,
                    viewport_rect.top() + 6.0,
                ))
                .order(egui::Order::Foreground)
                .show(&ctx, |ui| {
                    theme::floating_bar_frame().show(ui, |ui| {
                        ui.horizontal_wrapped(|ui| {
                            ui.spacing_mut().item_spacing.x = 2.0;
                            for t in [
                                AnnotationTool::Select,
                                AnnotationTool::Rectangle,
                                AnnotationTool::Ellipse,
                                AnnotationTool::Arrow,
                                AnnotationTool::Freehand,
                                AnnotationTool::Highlighter,
                                AnnotationTool::Mosaic,
                                AnnotationTool::Blur,
                                AnnotationTool::Spotlight,
                                AnnotationTool::Loupe,
                                AnnotationTool::Text,
                                AnnotationTool::StepNumber,
                                AnnotationTool::Eraser,
                            ] {
                                let is_active = self.active_tool == t;
                                let tone = if t == AnnotationTool::Eraser && is_active {
                                    IconButtonTone::Danger
                                } else {
                                    IconButtonTone::Default
                                };
                                let tip = if t == AnnotationTool::Eraser {
                                    "橡皮擦 (点击或拖动擦除标注)"
                                } else {
                                    t.label()
                                };
                                if tool_icon_button_toned(
                                    ui,
                                    tool_to_icon(t),
                                    is_active,
                                    true,
                                    tone,
                                    30.0,
                                    tip,
                                )
                                .clicked()
                                {
                                    self.active_tool = t;
                                    self.draft_pin = None;
                                    if t != AnnotationTool::Select {
                                        self.selected_annotation = None;
                                        self.dragging_annotation = None;
                                        self.dragging_handle = None;
                                    }
                                }
                            }
                            theme::vertical_divider(ui, 18.0);
                            if matches!(
                                self.active_tool,
                                AnnotationTool::Rectangle | AnnotationTool::Ellipse
                            ) {
                                let lbl = if self.filled_shapes {
                                    "实心"
                                } else {
                                    "空心"
                                };
                                if theme::segmented_chip(ui, lbl, self.filled_shapes, true)
                                    .clicked()
                                {
                                    self.filled_shapes = !self.filled_shapes;
                                }
                            }
                            if matches!(
                                self.active_tool,
                                AnnotationTool::Rectangle
                                    | AnnotationTool::Ellipse
                                    | AnnotationTool::Arrow
                                    | AnnotationTool::Freehand
                            ) && theme::segmented_chip(ui, "虚线", self.dashed_shapes, true)
                                .clicked()
                            {
                                self.dashed_shapes = !self.dashed_shapes;
                            }
                            if theme::segmented_chip(ui, "阴影", self.shadow_shapes, true).clicked()
                            {
                                self.shadow_shapes = !self.shadow_shapes;
                            }
                            if self.active_tool == AnnotationTool::Loupe {
                                for z in [2.0_f32, 2.5, 3.0, 4.0] {
                                    let active = (self.loupe_zoom - z).abs() < 0.1;
                                    let lbl = if (z - 2.5).abs() < 0.05 {
                                        "2.5x".to_string()
                                    } else {
                                        format!("{}x", z as u32)
                                    };
                                    if theme::segmented_chip(ui, &lbl, active, true)
                                        .on_hover_text("放大镜倍率")
                                        .clicked()
                                    {
                                        self.loupe_zoom = z;
                                    }
                                }
                            }
                            if self.active_tool == AnnotationTool::Text {
                                for sz in [14.0_f32, 20.0, 28.0, 36.0] {
                                    let active = (self.text_font_size - sz).abs() < 0.5;
                                    if theme::segmented_chip(
                                        ui,
                                        &format!("{}", sz as u32),
                                        active,
                                        true,
                                    )
                                    .clicked()
                                    {
                                        self.text_font_size = sz;
                                        if let Some(idx) = self.selected_annotation {
                                            self.annotations.update_text_font_size(idx, sz);
                                        }
                                    }
                                }
                            }
                            if self.active_tool == AnnotationTool::StepNumber {
                                let cur_step = self.annotations.peek_next_step_number();
                                if theme::segmented_chip(ui, "-", false, cur_step > 1).clicked() {
                                    self.annotations
                                        .set_next_step_number(cur_step.saturating_sub(1).max(1));
                                }
                                ui.label(theme::semibold(
                                    format!("#{cur_step}"),
                                    11.5,
                                    theme::ACCENT,
                                ));
                                if theme::segmented_chip(ui, "+", false, true).clicked() {
                                    self.annotations
                                        .set_next_step_number(cur_step.saturating_add(1));
                                }
                            }
                            theme::vertical_divider(ui, 18.0);
                            for (r_dot, w_val) in [(2.0_f32, 2.5_f32), (3.2, 4.5), (4.5, 7.5)] {
                                let sel_w = (self.stroke_px - w_val).abs() < 0.2;
                                let (rr, resp) =
                                    ui.allocate_exact_size(Vec2::splat(18.0), Sense::click());
                                if sel_w {
                                    ui.painter().circle_stroke(
                                        rr.center(),
                                        7.5,
                                        Stroke::new(1.3, theme::ACCENT),
                                    );
                                }
                                ui.painter().circle_filled(
                                    rr.center(),
                                    r_dot,
                                    if sel_w {
                                        theme::ACCENT
                                    } else {
                                        theme::TEXT_SECONDARY
                                    },
                                );
                                if resp.clicked() {
                                    self.stroke_px = w_val;
                                }
                            }
                            for swatch in RgbaColor::PALETTE {
                                let col = Color32::from_rgba_unmultiplied(
                                    swatch.r, swatch.g, swatch.b, swatch.a,
                                );
                                let (r, resp) =
                                    ui.allocate_exact_size(Vec2::splat(16.0), Sense::click());
                                ui.painter().circle_filled(r.center(), 5.5, col);
                                ui.painter().circle_stroke(
                                    r.center(),
                                    5.5,
                                    Stroke::new(1.0, theme::BORDER_STRONG),
                                );
                                if self.active_color == swatch {
                                    ui.painter().circle_stroke(
                                        r.center(),
                                        7.5,
                                        Stroke::new(1.4, theme::ACCENT),
                                    );
                                }
                                if resp.clicked() {
                                    self.active_color = swatch;
                                    if let Some(idx) = self.selected_annotation {
                                        self.annotations.set_color(idx, swatch);
                                    }
                                }
                            }
                            theme::vertical_divider(ui, 18.0);
                            if tool_icon_button(
                                ui,
                                IconKind::Undo,
                                false,
                                self.annotations.can_undo(),
                                "撤销 (Ctrl+Z)",
                            )
                            .clicked()
                            {
                                self.annotations.undo();
                                self.selected_annotation = None;
                            }
                            if tool_icon_button(
                                ui,
                                IconKind::Redo,
                                false,
                                self.annotations.can_redo(),
                                "重做 (Ctrl+Y)",
                            )
                            .clicked()
                            {
                                self.annotations.redo();
                                self.selected_annotation = None;
                            }
                            if action_pill_button(ui, IconKind::Check, "应用", true, true).clicked()
                            {
                                apply_ann = true;
                            }
                            if action_pill_button(ui, IconKind::Close, "取消", false, true)
                                .clicked()
                            {
                                cancel_ann = true;
                            }
                        });
                    });
                });
            if apply_ann {
                let base = self.export_image();
                let baked = render_annotations(&base, self.annotations.items());
                self.annotating = false;
                self.annotations.clear();
                self.draft_pin = None;
                self.selected_annotation = None;
                self.dragging_annotation = None;
                self.dragging_handle = None;
                self.apply_image_transform(&ctx, baked, "已应用标注");
            } else if cancel_ann {
                self.annotating = false;
                self.annotations.clear();
                self.draft_pin = None;
                self.selected_annotation = None;
                self.dragging_annotation = None;
                self.dragging_handle = None;
                self.effect_preview = None;
                self.show_toast("已取消二次标注");
            }
        } else if picker_active {
            ctx.set_cursor_icon(CursorIcon::Crosshair);
            if let Some(pt_img) = ptr_img {
                let ix = (pt_img.0.floor() as i32).clamp(0, self.image.width as i32 - 1) as u32;
                let iy = (pt_img.1.floor() as i32).clamp(0, self.image.height as i32 - 1) as u32;
                if let Some(val) = format_pixel_color(&self.image, ix, iy, self.color_format) {
                    if !ctx.is_pointer_over_egui() && bg_resp.clicked() {
                        self.copy_text_action(&val);
                    }
                    if let Some(hover) = ctx.input(|i| i.pointer.hover_pos()) {
                        let px_idx = ((iy * self.image.width + ix) * 4) as usize;
                        let sw_col = Color32::from_rgb(
                            self.image.bgra[px_idx + 2],
                            self.image.bgra[px_idx + 1],
                            self.image.bgra[px_idx],
                        );
                        let bx = (hover.x + 14.0).clamp(
                            viewport_rect.left() + 4.0,
                            (viewport_rect.right() - 165.0).max(viewport_rect.left() + 4.0),
                        );
                        let by = (hover.y + 14.0).clamp(
                            viewport_rect.top() + 4.0,
                            (viewport_rect.bottom() - 48.0).max(viewport_rect.top() + 4.0),
                        );
                        let badge =
                            EguiRect::from_min_size(Pos2::new(bx, by), Vec2::new(166.0, 44.0));
                        painter.rect_filled(
                            badge.translate(Vec2::new(0.0, 2.0)),
                            CornerRadius::same(8),
                            Color32::from_rgba_unmultiplied(15, 23, 42, 34),
                        );
                        painter.rect_filled(badge, CornerRadius::same(8), theme::SURFACE_FLOAT);
                        painter.rect_stroke(
                            badge,
                            CornerRadius::same(8),
                            Stroke::new(1.0, theme::BORDER_FLOAT),
                            StrokeKind::Inside,
                        );
                        let sw = EguiRect::from_min_size(
                            badge.min + Vec2::splat(8.0),
                            Vec2::splat(26.0),
                        );
                        painter.rect_filled(sw, CornerRadius::same(5), sw_col);
                        painter.rect_stroke(
                            sw,
                            CornerRadius::same(5),
                            Stroke::new(1.0, theme::BORDER_STRONG),
                            StrokeKind::Inside,
                        );
                        painter.text(
                            Pos2::new(sw.right() + 7.0, badge.top() + 7.0),
                            Align2::LEFT_TOP,
                            &val,
                            FontId::monospace(11.0),
                            theme::TEXT_PRIMARY,
                        );
                        painter.text(
                            Pos2::new(sw.right() + 7.0, badge.top() + 23.0),
                            Align2::LEFT_TOP,
                            format!("{} · Shift切换 · 点击复制", self.color_format.label()),
                            FontId::proportional(9.5),
                            theme::TEXT_MUTED,
                        );
                    }
                }
            }
        } else if let Some(start_img) = self.dragging_ocr_start {
            if let Some(cur_img) = ptr_img {
                if let PinOcrState::Ready(res) = &self.ocr_state {
                    self.selected_span = select_ocr_words_in_drag(&res.lines, start_img, cur_img);
                }
            }
            ctx.set_cursor_icon(CursorIcon::Text);
            if bg_resp.drag_stopped() {
                self.dragging_ocr_start = None;
                let txt = self.selected_span.text.clone();
                if !txt.is_empty() {
                    self.copy_text_action(&txt);
                }
            }
        } else if bg_resp.drag_started_by(egui::PointerButton::Primary) {
            let start_ocr =
                !alt_down && self.view.show_ocr_boxes && (shift_down || hovered_ocr_line.is_some());
            if start_ocr {
                if let Some(pt) = ptr_img {
                    self.dragging_ocr_start = Some(pt);
                    if let PinOcrState::Ready(res) = &self.ocr_state {
                        self.selected_span = select_ocr_words_in_drag(&res.lines, pt, pt);
                    }
                    ctx.set_cursor_icon(CursorIcon::Text);
                }
            } else if ctrl_down {
                self.selected_span = SelectedOcrSpan::default();
                let exp = self.export_image();
                match crate::drag_drop::start_image_drag(exp.as_ref(), "pin") {
                    Ok(true) => self.show_toast("已拖出贴图到外部应用"),
                    Ok(false) => {}
                    Err(e) => self.show_toast(format!("拖出失败: {e}")),
                }
                self.drag_move = None;
            } else {
                self.selected_span = SelectedOcrSpan::default();
                if !self.begin_magnetic_drag() {
                    ctx.send_viewport_cmd(ViewportCommand::StartDrag);
                }
            }
        } else if bg_resp.dragged_by(egui::PointerButton::Primary) && self.drag_move.is_some() {
            self.update_magnetic_drag(alt_down);
        } else if bg_resp.drag_stopped() && self.drag_move.is_some() {
            self.drag_move = None;
        } else if bg_resp.middle_clicked() {
            self.toggle_collapsed(&ctx);
            return;
        } else if bg_resp.double_clicked() && hovered_ocr_line.is_none() {
            if self.note_text.is_some() && self.on_render_note_image.is_some() {
                self.editing_note = true;
                self.note_draft = self.note_text.clone().unwrap_or_default();
                return;
            }
            self.request_close(&ctx);
            return;
        } else if self.view.show_ocr_boxes && (hovered_ocr_line.is_some() || shift_down) {
            ctx.set_cursor_icon(CursorIcon::Text);
        } else {
            ctx.set_cursor_icon(CursorIcon::Grab);
        }

        // Hold Space while inline translation overlay is active to peek at the original image.
        let peek_original = self.inline_translate_overlay
            && !self.inline_tr_running
            && !ctx.egui_wants_keyboard_input()
            && ctx.input(|i| i.key_down(Key::Space));

        // Draw seamless opaque in-place translated blocks directly over matching paragraphs.
        if self.inline_translate_overlay && !self.view.collapsed && !peek_original {
            paint_inline_translations(
                painter,
                viewport_rect.min,
                sx,
                sy,
                viewport_rect,
                &self.inline_translations,
            );
        }

        // Draw subtle OCR hover & selected word highlights directly on the pinned image.
        if self.view.show_ocr_boxes {
            if let PinOcrState::Ready(res) = &self.ocr_state {
                if let Some(idx) = hovered_ocr_line {
                    if let Some(line) = res.lines.get(idx) {
                        let r = ocr_rect_to_egui(viewport_rect.min, line.rect, sx, sy);
                        painter.rect_stroke(
                            r,
                            CornerRadius::same(2),
                            Stroke::new(1.0, Color32::from_rgba_unmultiplied(217, 119, 6, 170)),
                            StrokeKind::Inside,
                        );
                    }
                }
            }
            for &wr in &self.selected_span.word_rects {
                let r = ocr_rect_to_egui(viewport_rect.min, wr, sx, sy);
                painter.rect_filled(
                    r,
                    CornerRadius::same(2),
                    Color32::from_rgba_unmultiplied(37, 99, 235, 85),
                );
            }
        }

        let border_color = if self.view.click_through {
            theme::WARNING
        } else if !self.selected_span.word_rects.is_empty() || self.view.always_on_top {
            theme::ACCENT
        } else {
            theme::BORDER_STRONG
        };
        painter.rect_stroke(
            viewport_rect,
            CornerRadius::ZERO,
            Stroke::new(1.5, border_color),
            StrokeKind::Inside,
        );

        let mut hover_drag_req = false;
        let mut hover_copy_req = false;
        let mut hover_ocr_req = false;
        let mut hover_translate_req = false;
        let mut hover_annotate_req = false;
        let mut hover_rotate_req = false;
        let mut hover_collapse_req = false;
        let mut hover_top_req = false;
        let mut hover_close_req = false;
        let pointer_in_win = ctx.input(|i| {
            i.pointer
                .hover_pos()
                .is_some_and(|p| viewport_rect.contains(p))
        });
        if self.compare_mode
            && !self.inline_translate_overlay
            && !self.show_translate_panel
            && !self.view.collapsed
            && !self.view.click_through
            && viewport_rect.width() >= 150.0
        {
            let mut restore_compare_req = false;
            egui::Area::new(egui::Id::unique(("pin_compare_pill", self.pin_id)))
                .fixed_pos(Pos2::new(
                    viewport_rect.left() + 8.0,
                    viewport_rect.top() + 8.0,
                ))
                .order(egui::Order::Foreground)
                .show(&ctx, |ui| {
                    theme::floating_sub_bar_frame().show(ui, |ui| {
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = 6.0;
                            ui.label(theme::semibold(
                                "叠图对比 50% · 按 D 还原",
                                11.0,
                                theme::ACCENT,
                            ));
                            if theme::segmented_chip(ui, "还原", false, true).clicked() {
                                restore_compare_req = true;
                            }
                        });
                    });
                });
            if restore_compare_req {
                self.toggle_compare_mode(&ctx);
            }
        }
        if self.inline_translate_overlay
            && !self.show_translate_panel
            && !self.view.collapsed
            && !self.view.click_through
            && !self.menu_open.load(Ordering::Acquire)
            && (pointer_in_win || self.inline_tr_running)
            && viewport_rect.width() >= 180.0
        {
            let mut hide_inline_req = false;
            let mut open_card_req = false;
            egui::Area::new(egui::Id::unique(("pin_inline_tr_pill", self.pin_id)))
                .fixed_pos(Pos2::new(
                    viewport_rect.left() + 8.0,
                    viewport_rect.top() + 8.0,
                ))
                .order(egui::Order::Foreground)
                .show(&ctx, |ui| {
                    theme::floating_sub_bar_frame().show(ui, |ui| {
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = 6.0;
                            if self.inline_tr_running {
                                ui.spinner();
                                let prog = if self.inline_tr_total > 0 {
                                    format!(
                                        "原位翻译 {}/{}...",
                                        self.inline_tr_done, self.inline_tr_total
                                    )
                                } else {
                                    "原位翻译中...".to_string()
                                };
                                ui.label(theme::semibold(prog, 11.5, theme::ACCENT));
                            } else if peek_original {
                                ui.label(theme::semibold(
                                    "对比原文中 (松开空格恢复)",
                                    11.5,
                                    theme::WARNING,
                                ));
                            } else {
                                ui.label(theme::semibold(
                                    "原位译文 · 按住空格看原文",
                                    11.5,
                                    theme::ACCENT,
                                ));
                            }
                            if theme::segmented_chip(ui, "看原文", false, true).clicked() {
                                hide_inline_req = true;
                            }
                            if theme::segmented_chip(ui, "译文卡片", false, true).clicked() {
                                open_card_req = true;
                            }
                        });
                    });
                });
            if hide_inline_req {
                self.inline_translate_overlay = false;
            }
            if open_card_req {
                self.show_translate_panel = true;
            }
        }
        if !self.view.click_through
            && !self.annotating
            && !self.crop_mode
            && !self.editing_note
            && !self.view.collapsed
            && !self.menu_open.load(Ordering::Acquire)
            && viewport_rect.width() >= 284.0
            && viewport_rect.height() >= 48.0
            && pointer_in_win
        {
            let bar_pos = Pos2::new(viewport_rect.right() - 288.0, viewport_rect.top() + 8.0);
            egui::Area::new(egui::Id::unique(("pin_hover_bar", self.pin_id)))
                .fixed_pos(bar_pos)
                .order(egui::Order::Foreground)
                .show(&ctx, |ui| {
                    theme::floating_bar_frame().show(ui, |ui| {
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = 2.0;
                            let drag_btn = ui
                                .add(
                                    egui::Button::new(
                                        RichText::new(crate::icons::icon_glyph(IconKind::DragOut))
                                            .family(egui::FontFamily::Name("icons".into()))
                                            .size(15.0)
                                            .color(theme::TEXT_SECONDARY),
                                    )
                                    .fill(Color32::TRANSPARENT)
                                    .stroke(Stroke::NONE)
                                    .corner_radius(CornerRadius::same(6))
                                    .min_size(Vec2::splat(28.0))
                                    .sense(Sense::drag()),
                                )
                                .on_hover_text("按住拖出图片到微信/钉钉/浏览器 (或 Ctrl+拖动贴图)");
                            if drag_btn.drag_started_by(egui::PointerButton::Primary) {
                                hover_drag_req = true;
                            }
                            if tool_icon_button(ui, IconKind::Copy, false, true, "复制 (Ctrl+C)")
                                .clicked()
                            {
                                hover_copy_req = true;
                            }
                            if tool_icon_button(
                                ui,
                                IconKind::Ocr,
                                self.show_ocr_panel,
                                self.ocr_engine.is_some()
                                    || matches!(self.ocr_state, PinOcrState::Ready(_)),
                                "OCR 文字识别弹窗 (T)",
                            )
                            .clicked()
                            {
                                hover_ocr_req = true;
                            }
                            if tool_icon_button(
                                ui,
                                IconKind::Translate,
                                self.show_translate_panel || self.inline_translate_overlay,
                                self.ocr_engine.is_some()
                                    || matches!(self.ocr_state, PinOcrState::Ready(_)),
                                "AI 翻译识别文字",
                            )
                            .clicked()
                            {
                                hover_translate_req = true;
                            }
                            if tool_icon_button(ui, IconKind::Annotate, false, true, "二次标注 (E)")
                                .clicked()
                            {
                                hover_annotate_req = true;
                            }
                            if tool_icon_button(
                                ui,
                                IconKind::Rotate,
                                false,
                                true,
                                "顺时针旋转 90° (R)",
                            )
                            .clicked()
                            {
                                hover_rotate_req = true;
                            }
                            if tool_icon_button(
                                ui,
                                IconKind::Collapse,
                                false,
                                true,
                                "收起为缩略图 (M)",
                            )
                            .clicked()
                            {
                                hover_collapse_req = true;
                            }
                            if tool_icon_button(
                                ui,
                                IconKind::Pin,
                                self.view.always_on_top,
                                true,
                                "置顶切换",
                            )
                            .clicked()
                            {
                                hover_top_req = true;
                            }
                            if tool_icon_button_toned(
                                ui,
                                IconKind::Close,
                                false,
                                true,
                                IconButtonTone::Danger,
                                28.0,
                                "关闭 (Esc)",
                            )
                            .clicked()
                            {
                                hover_close_req = true;
                            }
                        });
                    });
                });
        }

        if let Some(toast) = &self.toast {
            if Instant::now() < toast.expires_at {
                let galley = painter.layout_no_wrap(
                    toast.message.clone(),
                    FontId::proportional(11.5),
                    Color32::WHITE,
                );
                let pad = Vec2::new(14.0, 6.0);
                let box_rect = EguiRect::from_min_size(
                    viewport_rect.left_top() + Vec2::splat(8.0),
                    galley.size() + pad,
                );
                painter.rect_filled(box_rect, CornerRadius::same(7), theme::HUD_DARK_BG);
                painter.rect_stroke(
                    box_rect,
                    CornerRadius::same(7),
                    Stroke::new(1.0, theme::HUD_DARK_BORDER),
                    StrokeKind::Inside,
                );
                painter.galley(box_rect.min + Vec2::new(7.0, 3.0), galley, Color32::WHITE);
                ctx.request_repaint_after(Duration::from_millis(150));
            }
        }

        // Right-click native Fluent 2 context menu + hover toolbar actions.
        let mut copy_img_req = hover_copy_req;
        let mut copy_all_txt_req: Option<String> = None;
        let mut copy_para_req: Option<String> = None;
        let mut copy_tsv_req: Option<String> = None;
        let mut open_ocr_panel_req = hover_ocr_req;
        let mut rerun_ocr_req = false;
        let mut save_png_req = false;
        let mut annotate_req = hover_annotate_req;
        let mut crop_req = false;
        let mut color_pick_req = false;
        let mut translate_auto_req = hover_translate_req;
        let mut inline_tr_req = false;
        let mut edit_note_req = false;
        let mut rotate_req = hover_rotate_req;
        let mut flip_h_req = false;
        let mut flip_v_req = false;
        let mut collapse_req = hover_collapse_req;
        let mut toggle_top_req = hover_top_req;
        let mut toggle_pass_req = false;
        let mut toggle_boxes_req = false;
        let mut auto_redact_req = false;
        let mut toggle_beautify_req = false;
        let mut toggle_watermark_req = false;
        let mut toggle_compare_req = false;
        let mut opacity_preset_req: Option<f32> = None;
        let mut scale_preset_req: Option<f32> = None;
        let mut reset_req = false;
        let mut close_req = hover_close_req;

        let ocr_ready_lines = match &self.ocr_state {
            PinOcrState::Ready(res) if !res.text.trim().is_empty() => {
                Some((res.text.clone(), res.lines.clone()))
            }
            _ => None,
        };
        let ocr_running = matches!(self.ocr_state, PinOcrState::Running);
        let ocr_err = match &self.ocr_state {
            PinOcrState::Error(e) => Some(e.clone()),
            _ => None,
        };
        let can_translate_or_ocr = ocr_ready_lines.is_some() || self.ocr_engine.is_some();

        if bg_resp.secondary_clicked() {
            let mut pt = POINT::default();
            let got = unsafe { GetCursorPos(&mut pt).is_ok() };
            let anchor = if got {
                (pt.x, pt.y)
            } else {
                self.initial_screen_pos.unwrap_or((120, 120))
            };
            let spec = PinMenuSpec {
                has_ocr: ocr_ready_lines.is_some(),
                ocr_running,
                can_ocr: can_translate_or_ocr,
                show_ocr_panel: self.show_ocr_panel,
                ocr_error: ocr_err,
                inline_overlay: self.inline_translate_overlay,
                inline_running: self.inline_tr_running,
                inline_done: self.inline_tr_done,
                inline_total: self.inline_tr_total,
                show_ocr_boxes: self.view.show_ocr_boxes,
                has_note: self.note_text.is_some() && self.on_render_note_image.is_some(),
                annotating: self.annotating,
                crop_mode: self.crop_mode,
                color_pick_mode: self.color_pick_mode,
                beautify_enabled: self.beautify_opts.enabled,
                watermark_enabled: self.watermark_opts.enabled,
                compare_mode: self.compare_mode,
                always_on_top: self.view.always_on_top,
                collapsed: self.view.collapsed,
                click_through: self.view.click_through,
                opacity: self.view.opacity,
                scale: self.view.scale,
            };
            let (tx, rx) = mpsc::channel();
            self.menu_rx = Some(rx);
            open_pin_context_menu(anchor, spec, Arc::clone(&self.menu_open), tx, ctx.clone());
        }

        if let Some(rx) = &self.menu_rx {
            while let Ok(act) = rx.try_recv() {
                match act {
                    PinMenuAction::CopyImage => copy_img_req = true,
                    PinMenuAction::SaveAs => save_png_req = true,
                    PinMenuAction::ToggleOcrPanel => open_ocr_panel_req = true,
                    PinMenuAction::AiTranslate => translate_auto_req = true,
                    PinMenuAction::ToggleInlineTranslate => inline_tr_req = true,
                    PinMenuAction::CopyAllText => {
                        if let Some((txt, _)) = &ocr_ready_lines {
                            copy_all_txt_req = Some(txt.clone());
                        }
                    }
                    PinMenuAction::CopyParagraphs => {
                        if let Some((_, lines)) = &ocr_ready_lines {
                            copy_para_req = Some(format_ocr_paragraphs(lines));
                        }
                    }
                    PinMenuAction::CopyTableTsv => {
                        if let Some((_, lines)) = &ocr_ready_lines {
                            copy_tsv_req = Some(format_ocr_table_tsv(lines));
                        }
                    }
                    PinMenuAction::AutoRedact => auto_redact_req = true,
                    PinMenuAction::ToggleOcrBoxes => toggle_boxes_req = true,
                    PinMenuAction::RerunOcr => rerun_ocr_req = true,
                    PinMenuAction::EditNote => edit_note_req = true,
                    PinMenuAction::Annotate => annotate_req = true,
                    PinMenuAction::Crop => crop_req = true,
                    PinMenuAction::ToggleColorPick => color_pick_req = true,
                    PinMenuAction::Rotate90 => rotate_req = true,
                    PinMenuAction::FlipH => flip_h_req = true,
                    PinMenuAction::FlipV => flip_v_req = true,
                    PinMenuAction::ToggleBeautify => toggle_beautify_req = true,
                    PinMenuAction::ToggleWatermark => toggle_watermark_req = true,
                    PinMenuAction::ResetView => reset_req = true,
                    PinMenuAction::ToggleTopmost => toggle_top_req = true,
                    PinMenuAction::ToggleCollapse => collapse_req = true,
                    PinMenuAction::ToggleClickThrough => toggle_pass_req = true,
                    PinMenuAction::ToggleCompareMode => toggle_compare_req = true,
                    PinMenuAction::SetOpacity(v) => opacity_preset_req = Some(v),
                    PinMenuAction::SetScale(v) => scale_preset_req = Some(v),
                    PinMenuAction::ClosePin => close_req = true,
                }
            }
            if !self.menu_open.load(Ordering::Acquire) {
                self.menu_rx = None;
            }
        }

        if hover_drag_req {
            let exp = self.export_image();
            match crate::drag_drop::start_image_drag(exp.as_ref(), "pin") {
                Ok(true) => self.show_toast("已拖出贴图到外部应用"),
                Ok(false) => {}
                Err(e) => self.show_toast(format!("拖出失败: {e}")),
            }
            self.drag_move = None;
        }
        if copy_img_req {
            self.copy_image_action();
        } else if let Some(txt) = copy_all_txt_req {
            self.copy_text_action(&txt);
        } else if let Some(txt) = copy_para_req {
            self.copy_text_action(&txt);
        } else if let Some(txt) = copy_tsv_req {
            self.copy_text_action(&txt);
        } else if open_ocr_panel_req {
            self.open_or_toggle_ocr_panel(&ctx);
        } else if rerun_ocr_req {
            self.show_ocr_panel = true;
            self.show_translate_panel = false;
            self.trigger_ocr(&ctx);
        } else if save_png_req {
            self.save_image_action();
        } else if annotate_req {
            self.view.collapsed = false;
            self.annotating = true;
            self.crop_mode = false;
            self.sync_window_size(&ctx);
        } else if crop_req {
            self.view.collapsed = false;
            self.annotating = false;
            self.crop_mode = true;
            self.crop_rect = None;
            self.sync_window_size(&ctx);
            self.show_toast("请拖拽框选裁剪区域");
        } else if color_pick_req {
            self.color_pick_mode = !self.color_pick_mode;
            self.show_toast(if self.color_pick_mode {
                "取色模式已开启（Shift 切换格式，点击复制）"
            } else {
                "已退出取色模式"
            });
        } else if translate_auto_req {
            self.trigger_translate_auto(&ctx);
        } else if inline_tr_req {
            self.trigger_inline_translate_auto(&ctx);
        } else if edit_note_req {
            self.editing_note = true;
            self.note_draft = self.note_text.clone().unwrap_or_default();
        } else if let Some(opacity) = opacity_preset_req {
            self.compare_mode = false;
            self.view.opacity = opacity.clamp(0.15, 1.0);
            self.sync_native_attrs(&ctx);
            self.show_toast(format!(
                "透明度 {}%",
                (self.view.opacity * 100.0).round() as u32
            ));
        } else if toggle_compare_req {
            self.toggle_compare_mode(&ctx);
        } else if auto_redact_req {
            self.trigger_auto_redact_auto(&ctx);
        } else if toggle_beautify_req {
            self.toggle_beautify(&ctx);
        } else if toggle_watermark_req {
            self.toggle_watermark(&ctx);
        } else if let Some(scale) = scale_preset_req {
            self.view.collapsed = false;
            self.view.scale = scale.clamp(0.2, 8.0);
            self.sync_window_size(&ctx);
            self.show_toast(format!(
                "缩放 {}%",
                (self.view.scale * 100.0).round() as u32
            ));
        } else if rotate_req {
            let rot = self.image.rotate_90_cw();
            self.apply_image_transform(&ctx, rot, "已顺时针旋转 90°");
        } else if flip_h_req {
            let fl = self.image.flip_horizontal();
            self.apply_image_transform(&ctx, fl, "已水平翻转");
        } else if flip_v_req {
            let fl = self.image.flip_vertical();
            self.apply_image_transform(&ctx, fl, "已垂直翻转");
        } else if collapse_req {
            self.toggle_collapsed(&ctx);
        } else if toggle_top_req {
            self.toggle_topmost(&ctx);
        } else if toggle_pass_req {
            self.set_click_through(&ctx, true);
        } else if toggle_boxes_req {
            self.view.show_ocr_boxes = !self.view.show_ocr_boxes;
            if !self.view.show_ocr_boxes {
                self.selected_span = SelectedOcrSpan::default();
            }
        } else if reset_req {
            self.compare_mode = false;
            self.view.reset_view();
            self.sync_window_size(&ctx);
            self.sync_native_attrs(&ctx);
            self.show_toast("已重置 100%");
            self.sync_native_attrs(&ctx);
            self.show_toast("已重置 100%");
        } else if close_req {
            self.request_close(&ctx);
        }

        if self.show_ocr_panel && !self.view.collapsed {
            let mut ocr_close_req = false;
            let mut ocr_copy_req: Option<String> = None;
            let mut ocr_tr_req: Option<String> = None;
            let mut ocr_inline_req = false;
            let mut ocr_rerun_req = false;
            let card_w = (viewport_rect.width() - 20.0).clamp(240.0, 380.0);
            egui::Area::new(egui::Id::unique(("pin_ocr_card", self.pin_id)))
                .movable(true)
                .constrain_to(viewport_rect)
                .default_pos(Pos2::new(
                    viewport_rect.left() + 10.0,
                    viewport_rect.top() + 42.0,
                ))
                .order(egui::Order::Foreground)
                .show(&ctx, |ui| {
                    theme::floating_card_frame().show(ui, |ui| {
                        ui.set_width(card_w);
                        ui.horizontal(|ui| {
                            theme::draw_drag_grip(ui);
                            ui.label(theme::semibold("OCR 识别结果", 13.5, theme::TEXT_PRIMARY));
                            if let PinOcrState::Ready(res) = &self.ocr_state {
                                theme::status_pill(
                                    ui,
                                    &format!("{} 行", res.lines.len()),
                                    theme::ACCENT,
                                    theme::ACCENT_SOFT,
                                );
                            }
                            ui.with_layout(
                                egui::Layout::right_to_left(egui::Align::Center),
                                |ui| {
                                    if tool_icon_button_toned(
                                        ui,
                                        IconKind::Close,
                                        false,
                                        true,
                                        IconButtonTone::Danger,
                                        24.0,
                                        "关闭",
                                    )
                                    .clicked()
                                    {
                                        ocr_close_req = true;
                                    }
                                },
                            );
                        });
                        ui.add_space(6.0);
                        match &self.ocr_state {
                            PinOcrState::Idle => {
                                ui.label(
                                    RichText::new("点击下方按钮提取图片中的文字。")
                                        .size(12.5)
                                        .color(theme::TEXT_MUTED),
                                );
                                ui.add_space(6.0);
                                if theme::styled_button(
                                    ui,
                                    "开始识别",
                                    ButtonTone::Primary,
                                    self.ocr_engine.is_some(),
                                )
                                .clicked()
                                {
                                    ocr_rerun_req = true;
                                }
                            }
                            PinOcrState::Running => {
                                ui.horizontal(|ui| {
                                    ui.spinner();
                                    ui.label(
                                        RichText::new("正在识别文字...")
                                            .size(12.5)
                                            .color(theme::ACCENT),
                                    );
                                });
                            }
                            PinOcrState::Error(err) => {
                                ui.colored_label(theme::DANGER, err);
                                ui.add_space(6.0);
                                if theme::styled_button(
                                    ui,
                                    "重新识别",
                                    ButtonTone::Secondary,
                                    self.ocr_engine.is_some(),
                                )
                                .clicked()
                                {
                                    ocr_rerun_req = true;
                                }
                            }
                            PinOcrState::Ready(res) => {
                                let para_txt = format_ocr_paragraphs(&res.lines);
                                let tsv_txt = format_ocr_table_tsv(&res.lines);
                                if self.ocr_editable_text.trim().is_empty() {
                                    ui.label(
                                        RichText::new("未检测到可识别文本。")
                                            .size(12.5)
                                            .color(theme::TEXT_MUTED),
                                    );
                                } else {
                                    egui::Frame::NONE
                                        .fill(theme::SURFACE_SUBTLE)
                                        .stroke(Stroke::new(1.0, theme::BORDER_SUBTLE))
                                        .corner_radius(CornerRadius::same(8))
                                        .inner_margin(egui::Margin::same(8))
                                        .show(ui, |ui| {
                                            egui::ScrollArea::vertical()
                                                .max_height(175.0)
                                                .auto_shrink([false, true])
                                                .show(ui, |ui| {
                                                    let inner_w =
                                                        (ui.available_width() - 6.0).max(160.0);
                                                    ui.add(
                                                        egui::TextEdit::multiline(
                                                            &mut self.ocr_editable_text,
                                                        )
                                                        .frame(egui::Frame::NONE)
                                                        .desired_width(inner_w)
                                                        .font(FontId::proportional(12.5)),
                                                    );
                                                });
                                        });
                                }
                                ui.add_space(8.0);
                                ui.horizontal_wrapped(|ui| {
                                    ui.spacing_mut().item_spacing = Vec2::new(6.0, 6.0);
                                    let has_txt = !self.ocr_editable_text.trim().is_empty();
                                    if theme::styled_button(
                                        ui,
                                        "复制全文",
                                        ButtonTone::Primary,
                                        has_txt,
                                    )
                                    .clicked()
                                    {
                                        ocr_copy_req = Some(self.ocr_editable_text.clone());
                                    }
                                    if theme::styled_button(
                                        ui,
                                        "段落",
                                        ButtonTone::Secondary,
                                        !para_txt.is_empty(),
                                    )
                                    .clicked()
                                    {
                                        ocr_copy_req = Some(para_txt);
                                    }
                                    if theme::styled_button(
                                        ui,
                                        "表格",
                                        ButtonTone::Secondary,
                                        !tsv_txt.is_empty(),
                                    )
                                    .clicked()
                                    {
                                        ocr_copy_req = Some(tsv_txt);
                                    }
                                    if action_pill_button(
                                        ui,
                                        IconKind::Translate,
                                        "AI 翻译",
                                        false,
                                        has_txt,
                                    )
                                    .clicked()
                                    {
                                        ocr_tr_req = Some(self.ocr_editable_text.clone());
                                    }
                                    let inline_btn_lbl = if self.inline_tr_running {
                                        format!(
                                            "叠加 {}/{}",
                                            self.inline_tr_done, self.inline_tr_total
                                        )
                                    } else {
                                        "原位叠加".to_string()
                                    };
                                    if theme::segmented_chip(
                                        ui,
                                        &inline_btn_lbl,
                                        self.inline_translate_overlay,
                                        !self.inline_tr_running && has_txt,
                                    )
                                    .clicked()
                                    {
                                        ocr_inline_req = true;
                                    }
                                    if theme::styled_button(
                                        ui,
                                        "重识",
                                        ButtonTone::Ghost,
                                        self.ocr_engine.is_some(),
                                    )
                                    .clicked()
                                    {
                                        ocr_rerun_req = true;
                                    }
                                });
                            }
                        }
                    });
                });
            if let Some(txt) = ocr_copy_req {
                self.copy_text_action(&txt);
            }
            if let Some(txt) = ocr_tr_req {
                self.trigger_translate(&ctx, txt);
            } else if ocr_inline_req {
                self.trigger_inline_translate(&ctx);
            } else if ocr_rerun_req {
                self.trigger_ocr(&ctx);
            }
            if ocr_close_req {
                self.show_ocr_panel = false;
            }
        }

        if self.show_translate_panel {
            let mut copy_tr = None;
            let mut toggle_inline_tr = false;
            let mut close_tr = false;
            let card_w = (viewport_rect.width() - 20.0).clamp(210.0, 320.0);
            egui::Area::new(egui::Id::unique(("pin_translate_card", self.pin_id)))
                .movable(true)
                .constrain_to(viewport_rect)
                .default_pos(Pos2::new(
                    viewport_rect.left() + 10.0,
                    viewport_rect.top() + 42.0,
                ))
                .order(egui::Order::Foreground)
                .show(&ctx, |ui| {
                    theme::floating_card_frame().show(ui, |ui| {
                        ui.set_width(card_w);
                        ui.horizontal(|ui| {
                            theme::draw_drag_grip(ui);
                            ui.label(theme::semibold("AI 翻译结果", 13.5, theme::TEXT_PRIMARY));
                            if matches!(self.ocr_state, PinOcrState::Ready(_))
                                && theme::segmented_chip(
                                    ui,
                                    "原位叠加",
                                    self.inline_translate_overlay,
                                    !self.inline_tr_running,
                                )
                                .clicked()
                            {
                                toggle_inline_tr = true;
                            }
                            ui.with_layout(
                                egui::Layout::right_to_left(egui::Align::Center),
                                |ui| {
                                    if tool_icon_button_toned(
                                        ui,
                                        IconKind::Close,
                                        false,
                                        true,
                                        IconButtonTone::Danger,
                                        24.0,
                                        "关闭",
                                    )
                                    .clicked()
                                    {
                                        close_tr = true;
                                    }
                                },
                            );
                        });
                        ui.add_space(6.0);
                        match &self.translate_state {
                            PinTranslateState::Idle => {}
                            PinTranslateState::Running(partial) => {
                                if partial.is_empty() {
                                    ui.horizontal(|ui| {
                                        ui.spinner();
                                        ui.label(
                                            RichText::new("正在连接 AI 翻译...")
                                                .size(12.5)
                                                .color(theme::ACCENT),
                                        );
                                    });
                                } else {
                                    egui::Frame::NONE
                                        .fill(theme::SUCCESS_SOFT)
                                        .corner_radius(CornerRadius::same(8))
                                        .inner_margin(egui::Margin::same(10))
                                        .show(ui, |ui| {
                                            ui.horizontal(|ui| {
                                                ui.spinner();
                                                ui.label(theme::semibold(
                                                    "AI 译文生成中...",
                                                    11.5,
                                                    theme::SUCCESS,
                                                ));
                                            });
                                            ui.add_space(4.0);
                                            egui::ScrollArea::vertical().max_height(180.0).show(
                                                ui,
                                                |ui| {
                                                    ui.label(
                                                        RichText::new(partial)
                                                            .size(12.5)
                                                            .color(theme::TEXT_PRIMARY),
                                                    );
                                                },
                                            );
                                        });
                                }
                            }
                            PinTranslateState::Error(err) => {
                                ui.colored_label(theme::DANGER, err);
                            }
                            PinTranslateState::Ready(translated) => {
                                egui::Frame::NONE
                                    .fill(theme::SUCCESS_SOFT)
                                    .corner_radius(CornerRadius::same(8))
                                    .inner_margin(egui::Margin::same(10))
                                    .show(ui, |ui| {
                                        egui::ScrollArea::vertical().max_height(180.0).show(
                                            ui,
                                            |ui| {
                                                ui.add_space(2.0);
                                                ui.label(
                                                    RichText::new(translated)
                                                        .size(12.5)
                                                        .color(theme::TEXT_PRIMARY),
                                                );
                                            },
                                        );
                                    });
                                ui.add_space(8.0);
                                if theme::styled_button(ui, "复制译文", ButtonTone::Success, true)
                                    .clicked()
                                {
                                    copy_tr = Some(translated.clone());
                                }
                            }
                        }
                    });
                });
            if toggle_inline_tr {
                self.trigger_inline_translate(&ctx);
            }
            if let Some(t) = copy_tr {
                self.copy_text_action(&t);
            }
            if close_tr {
                self.show_translate_panel = false;
            }
        }

        if self.editing_note {
            let mut save_note = false;
            let mut cancel_note = false;
            let mut copy_note = false;
            egui::Area::new(egui::Id::unique(("pin_note_editor", self.pin_id)))
                .fixed_pos(Pos2::new(
                    viewport_rect.left() + 8.0,
                    viewport_rect.top() + 8.0,
                ))
                .order(egui::Order::Foreground)
                .show(&ctx, |ui| {
                    theme::floating_card_frame().show(ui, |ui| {
                        let editor_w = (viewport_rect.width() - 36.0).clamp(260.0, 440.0);
                        ui.set_width(editor_w);
                        ui.label(theme::semibold("编辑文本便签", 13.5, theme::TEXT_PRIMARY));
                        ui.add_space(6.0);
                        egui::Frame::NONE
                            .fill(theme::SURFACE_SUBTLE)
                            .stroke(Stroke::new(1.0, theme::BORDER_STRONG))
                            .corner_radius(CornerRadius::same(6))
                            .inner_margin(egui::Margin::same(6))
                            .show(ui, |ui| {
                                egui::ScrollArea::vertical()
                                    .max_height(180.0)
                                    .show(ui, |ui| {
                                        ui.add(
                                            egui::TextEdit::multiline(&mut self.note_draft)
                                                .desired_width(editor_w - 18.0)
                                                .desired_rows(5)
                                                .frame(egui::Frame::NONE),
                                        );
                                    });
                            });
                        if ctx.input(|i| i.modifiers.ctrl && i.key_pressed(Key::Enter)) {
                            save_note = true;
                        }
                        if ctx.input(|i| i.key_pressed(Key::Escape)) {
                            cancel_note = true;
                        }
                        ui.add_space(8.0);
                        ui.horizontal(|ui| {
                            if theme::styled_button(
                                ui,
                                "更新便签",
                                ButtonTone::Primary,
                                !self.note_draft.trim().is_empty(),
                            )
                            .clicked()
                            {
                                save_note = true;
                            }
                            if theme::styled_button(ui, "复制文本", ButtonTone::Secondary, true)
                                .clicked()
                            {
                                copy_note = true;
                            }
                            if theme::styled_button(ui, "取消", ButtonTone::Ghost, true).clicked()
                            {
                                cancel_note = true;
                            }
                        });
                    });
                });
            if copy_note {
                let text = self.note_draft.clone();
                self.copy_text_action(&text);
            }
            if save_note && !self.note_draft.trim().is_empty() {
                if let Some(render_fn) = self.on_render_note_image.clone() {
                    let next_text = self.note_draft.clone();
                    match render_fn(&next_text) {
                        Ok(img) => {
                            self.note_text = Some(next_text);
                            self.editing_note = false;
                            self.apply_image_transform(&ctx, img, "已更新文本便签");
                        }
                        Err(e) => self.show_toast(format!("渲染便签失败: {e}")),
                    }
                }
            } else if cancel_note {
                self.editing_note = false;
            }
        }
    }
}

fn find_own_window_by_title(title: &str) -> Option<HWND> {
    let mut wide: Vec<u16> = title.encode_utf16().collect();
    wide.push(0);
    unsafe {
        let hwnd = FindWindowW(None, PCWSTR(wide.as_ptr())).ok()?;
        let mut pid = 0u32;
        let _ = GetWindowThreadProcessId(hwnd, Some(&mut pid));
        if pid == GetCurrentProcessId() {
            Some(hwnd)
        } else {
            None
        }
    }
}

fn ocr_rect_to_egui(origin: Pos2, r: ocr::OcrRect, sx: f32, sy: f32) -> EguiRect {
    EguiRect::from_min_size(
        Pos2::new(origin.x + r.x * sx, origin.y + r.y * sy),
        Vec2::new((r.width * sx).max(2.0), (r.height * sy).max(2.0)),
    )
}

fn apply_native_hwnd_attrs(hwnd: HWND, opacity: f32, click_through: bool) {
    unsafe {
        let mut ex_style = GetWindowLongW(hwnd, GWL_EXSTYLE) as u32;
        let need_layered = opacity < 0.999 || click_through;
        if need_layered {
            ex_style |= WS_EX_LAYERED.0;
        } else {
            ex_style &= !WS_EX_LAYERED.0;
        }
        if click_through {
            ex_style |= WS_EX_TRANSPARENT.0;
        } else {
            ex_style &= !WS_EX_TRANSPARENT.0;
        }
        let _ = SetWindowLongW(hwnd, GWL_EXSTYLE, ex_style as i32);

        if need_layered {
            let alpha = (opacity.clamp(0.15, 1.0) * 255.0).round() as u8;
            let _ = SetLayeredWindowAttributes(hwnd, COLORREF(0), alpha, LWA_ALPHA);
        }
        let _ = SetWindowPos(
            hwnd,
            None,
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
        );
    }
}

fn signal_ready_event(name: &str) {
    let mut wide: Vec<u16> = name.encode_utf16().collect();
    wide.push(0);
    unsafe {
        if let Ok(h) = OpenEventW(EVENT_MODIFY_STATE, false, PCWSTR(wide.as_ptr())) {
            let _ = SetEvent(h);
            let _ = CloseHandle(h);
        }
    }
}

fn is_unlock_passthrough_pressed() -> bool {
    unsafe {
        let ctrl = (GetAsyncKeyState(VK_CONTROL.0 as i32) as u16 & 0x8000) != 0;
        let alt = (GetAsyncKeyState(VK_MENU.0 as i32) as u16 & 0x8000) != 0;
        let x = (GetAsyncKeyState(b'X' as i32) as u16 & 0x8000) != 0;
        ctrl && alt && x
    }
}

fn monitor_work_rect_at(pt: POINT) -> Rect {
    unsafe {
        let hmon = MonitorFromPoint(pt, MONITOR_DEFAULTTONEAREST);
        let mut mi = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        if GetMonitorInfoW(hmon, &mut mi).as_bool() {
            Rect::new(
                mi.rcWork.left,
                mi.rcWork.top,
                mi.rcWork.right - mi.rcWork.left,
                mi.rcWork.bottom - mi.rcWork.top,
            )
        } else {
            Rect::new(0, 0, 1920, 1080)
        }
    }
}

fn collect_sibling_pin_rects(self_hwnd: HWND) -> Vec<Rect> {
    struct EnumCtx {
        self_raw: isize,
        rects: Vec<Rect>,
    }
    unsafe extern "system" fn enum_proc(hwnd: HWND, lparam: LPARAM) -> BOOL {
        let ctx = &mut *(lparam.0 as *mut EnumCtx);
        if (hwnd.0 as isize) == ctx.self_raw || !IsWindowVisible(hwnd).as_bool() {
            return BOOL(1);
        }
        let mut buf = [0u16; 128];
        let len = GetWindowTextW(hwnd, &mut buf);
        if len <= 0 {
            return BOOL(1);
        }
        let title = String::from_utf16_lossy(&buf[..len as usize]);
        if title == "flashpin pin" || title.starts_with("闪贴 · 贴图 #") {
            let mut rc = RECT::default();
            if GetWindowRect(hwnd, &mut rc).is_ok() {
                let w = rc.right - rc.left;
                let h = rc.bottom - rc.top;
                if w > 0 && h > 0 {
                    ctx.rects.push(Rect::new(rc.left, rc.top, w, h));
                }
            }
        }
        BOOL(1)
    }

    let mut ctx = EnumCtx {
        self_raw: self_hwnd.0 as isize,
        rects: Vec::new(),
    };
    unsafe {
        let _ = EnumWindows(Some(enum_proc), LPARAM(&mut ctx as *mut EnumCtx as isize));
    }
    ctx.rects
}

/// Magnetically snaps a dragged pin window `(x, y)` against monitor work-area edges and
/// sibling pin window boundaries within `threshold` physical pixels.
pub fn snap_pin_window_pos(
    proposed: (i32, i32),
    size: (i32, i32),
    work_rect: Rect,
    sibling_rects: &[Rect],
    threshold: i32,
) -> (i32, i32) {
    let w = size.0.max(1);
    let h = size.1.max(1);
    let thr = threshold.max(0);

    let mut x_candidates = Vec::with_capacity(4 + sibling_rects.len() * 4);
    let mut y_candidates = Vec::with_capacity(4 + sibling_rects.len() * 4);

    x_candidates.push(work_rect.x);
    x_candidates.push(work_rect.right() - w);
    y_candidates.push(work_rect.y);
    y_candidates.push(work_rect.bottom() - h);

    for sib in sibling_rects {
        // Vertical overlap check so X-snaps prioritize nearby siblings, plus flush edge alignment.
        let y_near = proposed.1 < sib.bottom() + 48 && proposed.1 + h > sib.y - 48;
        if y_near {
            x_candidates.push(sib.right());
            x_candidates.push(sib.x - w);
            x_candidates.push(sib.x);
            x_candidates.push(sib.right() - w);
        }
        let x_near = proposed.0 < sib.right() + 48 && proposed.0 + w > sib.x - 48;
        if x_near {
            y_candidates.push(sib.bottom());
            y_candidates.push(sib.y - h);
            y_candidates.push(sib.y);
            y_candidates.push(sib.bottom() - h);
        }
    }

    let snap_axis = |val: i32, targets: &[i32]| -> i32 {
        let mut best_val = val;
        let mut best_dist = thr + 1;
        for &target in targets {
            let d = (val - target).abs();
            if d < best_dist {
                best_dist = d;
                best_val = target;
            }
        }
        best_val
    };

    (
        snap_axis(proposed.0, &x_candidates),
        snap_axis(proposed.1, &y_candidates),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn snap_pin_window_aligns_to_screen_and_sibling_edges() {
        let work = Rect::new(0, 0, 1920, 1040);
        let sib = Rect::new(300, 200, 240, 180);

        // Snap to top-left work area within 10px
        assert_eq!(
            snap_pin_window_pos((7, -6), (200, 150), work, &[sib], 10),
            (0, 0)
        );

        // Snap flush right next to sibling & top-aligned within 10px
        assert_eq!(
            snap_pin_window_pos((545, 206), (200, 150), work, &[sib], 10),
            (540, 200)
        );

        // Outside threshold remains free
        assert_eq!(
            snap_pin_window_pos((100, 100), (200, 150), work, &[sib], 10),
            (100, 100)
        );
    }
}
