use std::collections::VecDeque;
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use annotator::{
    apply_rounded_corners, apply_watermark, beautify_image, expand_watermark_tokens_now,
    render_annotations, render_pixel_effects_only, smooth_polyline, AnnotationHandle,
    AnnotationItem, AnnotationShape, AnnotationStack, AnnotationTool, BeautifyOptions,
    BeautifyPreset, RgbaColor, WatermarkMode, WatermarkOptions, WindowFrameStyle,
};
use anyhow::anyhow;
use capture::{CapturedImage, Point, Rect};
use eframe::egui;
use egui::{
    epaint::text::{Blob, HintingTarget, SmoothHinting, VariationCoords},
    Align2, Color32, ColorImage, CornerRadius, CursorIcon, FontData, FontDefinitions, FontFamily,
    FontId, FontTweak, Key, Pos2, Rect as EguiRect, Sense, Stroke, StrokeKind, TextureHandle,
    TextureOptions, Vec2, ViewportCommand, WindowLevel,
};
use ocr::{
    detect_qr_codes, detect_sensitive_boxes, format_ocr_paragraphs, format_ocr_table_tsv,
    OcrEngine, OcrResult,
};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use region_detect::{detect_visual_box_at, RegionDetector, Win32RegionDetector};
use windows::Win32::Foundation::{HWND, POINT, RECT};
use windows::Win32::UI::WindowsAndMessaging::{
    GetCursorPos, GetWindowRect, SetForegroundWindow, SetWindowPos, ShowWindow, HWND_NOTOPMOST,
    HWND_TOPMOST, SWP_HIDEWINDOW, SWP_NOACTIVATE, SWP_SHOWWINDOW, SW_HIDE, SW_SHOW,
};

use crate::icons::{
    action_pill_button, action_pill_button_toned, apply_polished_dark_theme, tool_icon_button,
    tool_icon_button_toned, IconButtonTone, IconKind,
};
use crate::inline_translate::{
    bake_inline_translations_into_image, group_ocr_lines_into_blocks, paint_inline_translations,
    translate_blocks_streaming, InlineTranslateEvent, InlineTranslationBlock,
};
use crate::pin_state::{point_hits_ocr_text, select_ocr_words_in_drag, SelectedOcrSpan};
use crate::pin_window::{
    CopyImageFn, CopyTextFn, PinInstance, PinSaveAsFn, PinWindowOptions, RenderNoteFn, SaveImageFn,
};
use crate::state::{
    apply_resize_handle, constrain_drag_end, format_pixel_color, hit_test_resize_handle,
    normalize_drag_rect, toolbar_position, ColorFormat, ResizeHandle, SnipAction,
    TranslateStreamFn, TranslateTextFn, ALL_CORNER_AND_EDGE_HANDLES,
};
use crate::theme::{self, ButtonTone};

const HOST_IDLE_EXIT_TTL: Duration = Duration::from_secs(90);

#[derive(Default)]
enum TranslateState {
    #[default]
    Idle,
    Running(String),
    Ready(String),
    Error(String),
}

enum TranslateStreamMsg {
    Delta(String),
    Done(String),
    Err(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ToolSlotGroup {
    Shape,
    Draw,
    Focus,
    Text,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum EffectsPopoverTab {
    #[default]
    Beautify,
    Watermark,
}

fn tool_slot_group(tool: AnnotationTool) -> Option<ToolSlotGroup> {
    match tool {
        AnnotationTool::Rectangle | AnnotationTool::Ellipse | AnnotationTool::Select => {
            Some(ToolSlotGroup::Shape)
        }
        AnnotationTool::Freehand | AnnotationTool::Highlighter => Some(ToolSlotGroup::Draw),
        AnnotationTool::Mosaic
        | AnnotationTool::Blur
        | AnnotationTool::Spotlight
        | AnnotationTool::Loupe => Some(ToolSlotGroup::Focus),
        AnnotationTool::Text | AnnotationTool::StepNumber => Some(ToolSlotGroup::Text),
        AnnotationTool::Arrow | AnnotationTool::Eraser => None,
    }
}

fn estimated_snip_toolbar_width(has_history: bool) -> f32 {
    if has_history {
        596.0
    } else {
        526.0
    }
}

fn paint_group_caret(painter: &egui::Painter, rect: EguiRect, active: bool) {
    let rb = rect.right_bottom() - Vec2::splat(3.5);
    let col = if active {
        theme::ACCENT
    } else {
        theme::TEXT_MUTED
    };
    painter.add(egui::Shape::convex_polygon(
        vec![rb, rb - Vec2::new(4.0, 0.0), rb - Vec2::new(0.0, 4.0)],
        col,
        Stroke::NONE,
    ));
}

/// Trigger payload delivered to a pre-warmed dormant snip overlay host.
pub struct SnipTrigger {
    pub screenshot: CapturedImage,
    pub preconverted_rgba: Option<Vec<u8>>,
    pub desktop_rect: Rect,
    pub auto_ocr: bool,
    pub ocr_engine: Option<Arc<dyn OcrEngine>>,
    pub last_rect: Option<Rect>,
    pub default_watermark: WatermarkOptions,
    pub on_translate_text: Option<TranslateTextFn>,
    pub on_translate_stream: Option<TranslateStreamFn>,
}

/// Shared callbacks provided once to the resident multi-pin host so both
/// in-process screenshot pins and tray/clipboard pins operate without cold spawning.
#[derive(Clone)]
pub struct PinHostCallbacks {
    pub ocr_engine: Option<Arc<dyn OcrEngine>>,
    pub auto_ocr: bool,
    pub on_copy_image: CopyImageFn,
    pub on_copy_text: CopyTextFn,
    pub on_save_image: SaveImageFn,
    pub on_save_as: Option<PinSaveAsFn>,
    pub on_translate_text: Option<TranslateTextFn>,
    pub on_translate_stream: Option<TranslateStreamFn>,
    pub on_render_note_image: Option<RenderNoteFn>,
}

/// Control messages accepted by [`run_prewarmed_snip_host`].
pub enum HostSignal {
    Trigger(SnipTrigger),
    SpawnPin(Box<PinWindowOptions>),
    TogglePinGroup(u8),
    RestoreLastPin,
    Quit,
}

/// Options passed to launch the fullscreen screenshot & instant OCR overlay.
pub struct SnipOverlayOptions {
    pub screenshot: CapturedImage,
    pub preconverted_rgba: Option<Vec<u8>>,
    pub desktop_rect: Rect,
    pub detector: Box<dyn RegionDetector>,
    pub ocr_engine: Option<Arc<dyn OcrEngine>>,
    pub auto_ocr: bool,
    pub last_rect: Option<Rect>,
    pub default_watermark: WatermarkOptions,
    pub on_translate_text: Option<TranslateTextFn>,
    pub on_translate_stream: Option<TranslateStreamFn>,
}

struct ClosedPinSnapshot {
    image: CapturedImage,
    pos: Option<(i32, i32)>,
    note_text: Option<String>,
    group: u8,
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum SelectionMode {
    Hovering,
    Dragging {
        start_px: (f32, f32),
        current_px: (f32, f32),
    },
    Selected,
    Adjusting {
        handle: ResizeHandle,
        start_rect: Rect,
        start_px: (f32, f32),
    },
}

enum OcrState {
    Idle,
    Running {
        started_at: Instant,
    },
    Ready {
        result: OcrResult,
        elapsed_ms: u128,
        editable_text: String,
    },
    Error(String),
}

struct PendingText {
    pos_local: (f32, f32),
    content: String,
    font_size: f32,
    request_focus: bool,
    edit_index: Option<usize>,
}

struct DraftAnnotation {
    tool: AnnotationTool,
    color: RgbaColor,
    stroke_px: f32,
    loupe_zoom: f32,
    filled: bool,
    dashed: bool,
    shadow: bool,
    constrain_shift: bool,
    start_local: (f32, f32),
    current_local: (f32, f32),
    points_local: Vec<(f32, f32)>,
}

impl DraftAnnotation {
    fn to_item(&self, sel: Rect) -> Option<AnnotationItem> {
        let max_w = sel.width as f32;
        let max_h = sel.height as f32;
        let end_local = constrain_drag_end(
            self.tool,
            self.start_local,
            self.current_local,
            self.constrain_shift,
        );
        let shape = match self.tool {
            AnnotationTool::Rectangle => {
                let rect = normalize_drag_rect(self.start_local, end_local, max_w, max_h)?;
                AnnotationShape::Rectangle {
                    rect,
                    filled: self.filled,
                }
            }
            AnnotationTool::Ellipse => {
                let rect = normalize_drag_rect(self.start_local, end_local, max_w, max_h)?;
                AnnotationShape::Ellipse {
                    rect,
                    filled: self.filled,
                }
            }
            AnnotationTool::Mosaic => {
                let rect = normalize_drag_rect(self.start_local, end_local, max_w, max_h)?;
                AnnotationShape::Mosaic {
                    rect,
                    block_size: 12,
                }
            }
            AnnotationTool::Blur => {
                let rect = normalize_drag_rect(self.start_local, end_local, max_w, max_h)?;
                AnnotationShape::Blur { rect, radius: 10 }
            }
            AnnotationTool::Spotlight => {
                let rect = normalize_drag_rect(self.start_local, end_local, max_w, max_h)?;
                AnnotationShape::Spotlight {
                    rect,
                    dim_alpha: 140,
                }
            }
            AnnotationTool::Loupe => {
                let dx = end_local.0 - self.start_local.0;
                let dy = end_local.1 - self.start_local.1;
                let dist = (dx * dx + dy * dy).sqrt();
                let target = if dist < 20.0 {
                    self.start_local
                } else {
                    end_local
                };
                let radius = if self.stroke_px <= 3.0 {
                    56.0
                } else if self.stroke_px <= 5.5 {
                    74.0
                } else {
                    96.0
                };
                AnnotationShape::Loupe {
                    source: self.start_local,
                    target,
                    radius,
                    zoom: self.loupe_zoom,
                }
            }
            AnnotationTool::Arrow => {
                let dx = end_local.0 - self.start_local.0;
                let dy = end_local.1 - self.start_local.1;
                if (dx * dx + dy * dy).sqrt() < 4.0 {
                    return None;
                }
                AnnotationShape::Arrow {
                    start: self.start_local,
                    end: end_local,
                }
            }
            AnnotationTool::Freehand => {
                if self.points_local.len() < 2 {
                    return None;
                }
                AnnotationShape::Freehand {
                    points: self.points_local.clone(),
                }
            }
            AnnotationTool::Highlighter => {
                if self.points_local.len() < 2 {
                    return None;
                }
                AnnotationShape::Highlighter {
                    points: self.points_local.clone(),
                }
            }
            AnnotationTool::Select
            | AnnotationTool::Text
            | AnnotationTool::StepNumber
            | AnnotationTool::Eraser => return None,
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

struct HostedPin {
    viewport_id: egui::ViewportId,
    builder: egui::ViewportBuilder,
    state: Arc<Mutex<PinInstance>>,
}

struct SnipOverlayApp {
    screenshot: Arc<CapturedImage>,
    preconverted_rgba: Option<Vec<u8>>,
    desktop_rect: Rect,
    detector: Box<dyn RegionDetector>,
    ocr_engine: Option<Arc<dyn OcrEngine>>,
    on_translate_text: Option<TranslateTextFn>,
    on_translate_stream: Option<TranslateStreamFn>,
    auto_ocr: bool,
    last_rect: Option<Rect>,

    texture: Option<TextureHandle>,
    effect_preview: Option<(u64, Rect, TextureHandle)>,
    mode: SelectionMode,
    hovered_region: Option<Rect>,
    hovered_label: String,
    visual_parent_rect: Option<Rect>,
    selected_rect: Option<Rect>,
    last_hover_px: Option<(i32, i32)>,
    color_format: ColorFormat,
    prev_shift_down: bool,

    annotations: AnnotationStack,
    active_tool: Option<AnnotationTool>,
    last_shape_tool: AnnotationTool,
    last_draw_tool: AnnotationTool,
    last_focus_tool: AnnotationTool,
    last_text_tool: AnnotationTool,
    active_color: RgbaColor,
    stroke_px: f32,
    loupe_zoom: f32,
    filled_shapes: bool,
    dashed_shapes: bool,
    shadow_shapes: bool,
    text_font_size: f32,
    draft_annotation: Option<DraftAnnotation>,
    pending_text: Option<PendingText>,
    selected_annotation: Option<usize>,
    dragging_annotation: Option<(usize, (f32, f32))>,
    dragging_handle: Option<(usize, AnnotationHandle)>,
    ann_context: Option<(usize, Pos2)>,

    ocr_state: OcrState,
    ocr_rx: Option<Receiver<(std::result::Result<OcrResult, String>, u128)>>,
    ocr_dragging_start: Option<(f32, f32)>,
    ocr_selected_span: SelectedOcrSpan,
    show_ocr_drawer: bool,
    auto_translate_after_ocr: bool,
    pending_auto_redact: bool,
    ocr_card_epoch: u64,
    translate_state: TranslateState,
    translate_rx: Option<Receiver<TranslateStreamMsg>>,
    inline_translate_overlay: bool,
    inline_translations: Vec<InlineTranslationBlock>,
    inline_tr_rx: Option<Receiver<InlineTranslateEvent>>,
    inline_tr_running: bool,
    inline_tr_done: usize,
    inline_tr_total: usize,
    qr_results: Vec<String>,
    qr_rx: Option<Receiver<Vec<String>>>,
    status_note: Option<String>,
    hwnd: Option<HWND>,
    applied_bounds: bool,
    opened_at: Instant,
    armed_for_input: bool,
    press_origin_px: Option<(f32, f32)>,

    host_mode: bool,
    dormant: bool,
    host_window_hidden: bool,
    dormant_frames_rendered: u8,
    wake_reveal_frames: u8,
    dormant_idle_since: Option<Instant>,
    pin_handoff: Option<(Arc<AtomicU8>, Instant)>,
    host_rx: Option<Receiver<HostSignal>>,
    host_pin_callbacks: Option<PinHostCallbacks>,
    hosted_pins: Vec<HostedPin>,
    closed_pins: VecDeque<ClosedPinSnapshot>,
    next_pin_id: u64,
    group_hidden: [bool; 5],
    rounded_crop: bool,
    beautify: BeautifyOptions,
    watermark: WatermarkOptions,
    default_watermark: WatermarkOptions,
    show_effects_popover: bool,
    effects_tab: EffectsPopoverTab,
    host_on_complete: Option<Arc<dyn Fn(SnipAction) + Send + Sync>>,

    outcome: Arc<Mutex<SnipAction>>,
}

/// Launches the borderless topmost screenshot overlay (`winit + wgpu + egui`)
/// and blocks until the user copies/saves/cancels.
pub fn run_snip_overlay(options: SnipOverlayOptions) -> anyhow::Result<SnipAction> {
    let outcome = Arc::new(Mutex::new(SnipAction::Cancelled));
    let outcome_clone = Arc::clone(&outcome);

    let init_w = (options.desktop_rect.width.max(64) as f32).min(1600.0);
    let init_h = (options.desktop_rect.height.max(64) as f32).min(1000.0);

    let viewport = egui::ViewportBuilder::default()
        .with_title("flashpin snip")
        .with_icon(crate::icons::app_icon_data())
        .with_visible(false)
        .with_decorations(false)
        .with_always_on_top()
        .with_taskbar(false)
        .with_drag_and_drop(false)
        .with_resizable(false)
        .with_active(true)
        .with_position([options.desktop_rect.x as f32, options.desktop_rect.y as f32])
        .with_inner_size([init_w, init_h]);

    let native_options = eframe::NativeOptions {
        viewport,
        wgpu_options: crate::theme::low_memory_wgpu_options(),
        ..Default::default()
    };

    let screenshot = Arc::new(options.screenshot);
    let preconverted_rgba = options.preconverted_rgba;
    let desktop_rect = options.desktop_rect;
    let auto_ocr = options.auto_ocr;
    let ocr_engine = options.ocr_engine;
    let on_translate_text = options.on_translate_text;
    let on_translate_stream = options.on_translate_stream;
    let last_rect = options.last_rect;
    let default_watermark = options.default_watermark;
    let mut detector = options.detector;
    detector.snapshot_desktop();

    let mut app_holder = Some((
        screenshot,
        preconverted_rgba,
        desktop_rect,
        detector,
        ocr_engine,
        on_translate_text,
        on_translate_stream,
        auto_ocr,
        last_rect,
        default_watermark,
    ));

    eframe::run_native(
        "flashpin snip",
        native_options,
        Box::new(move |cc| {
            install_cjk_fonts(&cc.egui_ctx);
            apply_polished_dark_theme(&cc.egui_ctx);
            let hwnd = cc.window_handle().ok().and_then(|wh| match wh.as_raw() {
                RawWindowHandle::Win32(h) => Some(HWND(h.hwnd.get() as *mut _)),
                _ => None,
            });
            let (
                screenshot,
                preconverted_rgba,
                desktop_rect,
                detector,
                ocr_engine,
                on_translate_text,
                on_translate_stream,
                auto_ocr,
                last_rect,
                default_watermark,
            ) = app_holder
                .take()
                .expect("eframe app creator is only invoked once");
            if let Some(h) = hwnd {
                theme::disable_window_transitions(h);
                theme::set_window_cloaked(h, true);
                unsafe {
                    let _ = SetWindowPos(
                        h,
                        Some(HWND_TOPMOST),
                        desktop_rect.x,
                        desktop_rect.y,
                        desktop_rect.width,
                        desktop_rect.height,
                        SWP_SHOWWINDOW,
                    );
                }
                cc.egui_ctx
                    .send_viewport_cmd(ViewportCommand::Visible(true));
            }
            let mut app = SnipOverlayApp {
                screenshot,
                preconverted_rgba,
                desktop_rect,
                detector,
                ocr_engine,
                on_translate_text,
                on_translate_stream,
                auto_ocr,
                last_rect,
                texture: None,
                effect_preview: None,
                mode: SelectionMode::Hovering,
                hovered_region: None,
                hovered_label: String::new(),
                visual_parent_rect: None,
                selected_rect: None,
                last_hover_px: None,
                color_format: ColorFormat::Hex,
                prev_shift_down: false,
                annotations: AnnotationStack::new(),
                active_tool: None,
                last_shape_tool: AnnotationTool::Rectangle,
                last_draw_tool: AnnotationTool::Freehand,
                last_focus_tool: AnnotationTool::Mosaic,
                last_text_tool: AnnotationTool::Text,
                active_color: RgbaColor::PALETTE[0],
                stroke_px: 3.0,
                loupe_zoom: 2.5,
                filled_shapes: false,
                dashed_shapes: false,
                shadow_shapes: false,
                text_font_size: 20.0,
                draft_annotation: None,
                pending_text: None,
                selected_annotation: None,
                dragging_annotation: None,
                dragging_handle: None,
                ann_context: None,
                ocr_state: OcrState::Idle,
                ocr_rx: None,
                ocr_dragging_start: None,
                ocr_selected_span: SelectedOcrSpan::default(),
                show_ocr_drawer: false,
                auto_translate_after_ocr: false,
                pending_auto_redact: false,
                ocr_card_epoch: 0,
                translate_state: TranslateState::Idle,
                translate_rx: None,
                inline_translate_overlay: false,
                inline_translations: Vec::new(),
                inline_tr_rx: None,
                inline_tr_running: false,
                inline_tr_done: 0,
                inline_tr_total: 0,
                qr_results: Vec::new(),
                qr_rx: None,
                status_note: None,
                hwnd,
                applied_bounds: true,
                opened_at: Instant::now(),
                armed_for_input: false,
                press_origin_px: None,
                host_mode: false,
                dormant: false,
                host_window_hidden: false,
                dormant_frames_rendered: 0,
                wake_reveal_frames: 0,
                dormant_idle_since: None,
                pin_handoff: None,
                host_rx: None,
                host_pin_callbacks: None,
                hosted_pins: Vec::new(),
                closed_pins: VecDeque::new(),
                next_pin_id: 0,
                group_hidden: [false; 5],
                rounded_crop: false,
                beautify: BeautifyOptions::default(),
                watermark: default_watermark.clone(),
                default_watermark,
                show_effects_popover: false,
                effects_tab: EffectsPopoverTab::Beautify,
                host_on_complete: None,
                outcome: outcome_clone,
            };
            let _ = app.ensure_texture(&cc.egui_ctx);
            Ok(Box::new(app))
        }),
    )
    .map_err(|e| anyhow!("failed to run snip overlay: {e}"))?;

    let final_action = outcome
        .lock()
        .map(|g| g.clone())
        .unwrap_or(SnipAction::Cancelled);
    Ok(final_action)
}

/// Launches a hidden, pre-warmed DX12/winit/egui overlay host that wakes up instantaneously
/// when triggered via `rx`, hiding itself again once `on_complete` fires.
pub fn run_prewarmed_snip_host(
    rx: Receiver<HostSignal>,
    wake_ctx: Arc<Mutex<Option<egui::Context>>>,
    pin_callbacks: PinHostCallbacks,
    on_complete: Arc<dyn Fn(SnipAction) + Send + Sync>,
) -> anyhow::Result<()> {
    let viewport = egui::ViewportBuilder::default()
        .with_title("flashpin snip host")
        .with_icon(crate::icons::app_icon_data())
        .with_decorations(false)
        .with_taskbar(false)
        .with_drag_and_drop(false)
        .with_resizable(false)
        .with_active(false)
        .with_mouse_passthrough(true)
        .with_visible(false)
        .with_position([-32000.0, -32000.0])
        .with_inner_size([16.0, 16.0]);

    let native_options = eframe::NativeOptions {
        viewport,
        wgpu_options: crate::theme::low_memory_wgpu_options(),
        ..Default::default()
    };

    let mut holder = Some((rx, wake_ctx, pin_callbacks, on_complete));

    eframe::run_native(
        "flashpin snip host",
        native_options,
        Box::new(move |cc| {
            install_cjk_fonts(&cc.egui_ctx);
            apply_polished_dark_theme(&cc.egui_ctx);
            let hwnd = cc.window_handle().ok().and_then(|wh| match wh.as_raw() {
                RawWindowHandle::Win32(h) => Some(HWND(h.hwnd.get() as *mut _)),
                _ => None,
            });
            let (rx, wake_ctx, pin_callbacks, on_complete) =
                holder.take().expect("host creator runs once");
            if let Ok(mut guard) = wake_ctx.lock() {
                *guard = Some(cc.egui_ctx.clone());
            }
            if let Some(h) = hwnd {
                theme::disable_window_transitions(h);
                unsafe {
                    let _ = ShowWindow(h, SW_HIDE);
                    let _ = SetWindowPos(
                        h,
                        Some(HWND_NOTOPMOST),
                        -32000,
                        -32000,
                        16,
                        16,
                        SWP_NOACTIVATE | SWP_HIDEWINDOW,
                    );
                }
            }
            let dummy = CapturedImage::new_filled(1, 1, [0, 0, 0, 255])?;
            Ok(Box::new(SnipOverlayApp {
                screenshot: Arc::new(dummy),
                preconverted_rgba: None,
                desktop_rect: Rect::new(0, 0, 16, 16),
                detector: Box::new(Win32RegionDetector::new()),
                ocr_engine: None,
                on_translate_text: None,
                on_translate_stream: None,
                auto_ocr: false,
                last_rect: None,
                texture: None,
                effect_preview: None,
                mode: SelectionMode::Hovering,
                hovered_region: None,
                hovered_label: String::new(),
                visual_parent_rect: None,
                selected_rect: None,
                last_hover_px: None,
                color_format: ColorFormat::Hex,
                prev_shift_down: false,
                annotations: AnnotationStack::new(),
                active_tool: None,
                last_shape_tool: AnnotationTool::Rectangle,
                last_draw_tool: AnnotationTool::Freehand,
                last_focus_tool: AnnotationTool::Mosaic,
                last_text_tool: AnnotationTool::Text,
                active_color: RgbaColor::PALETTE[0],
                stroke_px: 3.0,
                loupe_zoom: 2.5,
                filled_shapes: false,
                dashed_shapes: false,
                shadow_shapes: false,
                text_font_size: 20.0,
                draft_annotation: None,
                pending_text: None,
                selected_annotation: None,
                dragging_annotation: None,
                dragging_handle: None,
                ann_context: None,
                ocr_state: OcrState::Idle,
                ocr_rx: None,
                ocr_dragging_start: None,
                ocr_selected_span: SelectedOcrSpan::default(),
                show_ocr_drawer: false,
                auto_translate_after_ocr: false,
                pending_auto_redact: false,
                ocr_card_epoch: 0,
                translate_state: TranslateState::Idle,
                translate_rx: None,
                inline_translate_overlay: false,
                inline_translations: Vec::new(),
                inline_tr_rx: None,
                inline_tr_running: false,
                inline_tr_done: 0,
                inline_tr_total: 0,
                qr_results: Vec::new(),
                qr_rx: None,
                status_note: None,
                hwnd,
                applied_bounds: true,
                opened_at: Instant::now(),
                armed_for_input: false,
                press_origin_px: None,
                host_mode: true,
                dormant: true,
                host_window_hidden: false,
                dormant_frames_rendered: 0,
                wake_reveal_frames: 2,
                dormant_idle_since: Some(Instant::now()),
                pin_handoff: None,
                host_rx: Some(rx),
                host_pin_callbacks: Some(pin_callbacks),
                hosted_pins: Vec::new(),
                closed_pins: VecDeque::new(),
                next_pin_id: 0,
                group_hidden: [false; 5],
                rounded_crop: false,
                beautify: BeautifyOptions::default(),
                watermark: WatermarkOptions::default(),
                default_watermark: WatermarkOptions::default(),
                show_effects_popover: false,
                effects_tab: EffectsPopoverTab::Beautify,
                host_on_complete: Some(on_complete),
                outcome: Arc::new(Mutex::new(SnipAction::Cancelled)),
            }))
        }),
    )
    .map_err(|e| anyhow!("failed to run prewarmed snip host: {e}"))
}

impl SnipOverlayApp {
    fn ensure_texture(&mut self, ctx: &egui::Context) -> TextureHandle {
        if let Some(tex) = &self.texture {
            return tex.clone();
        }
        let expected_rgba = (self.screenshot.width as usize)
            .saturating_mul(self.screenshot.height as usize)
            .saturating_mul(4);
        let rgba = match self.preconverted_rgba.take() {
            Some(pre) if pre.len() == expected_rgba => pre,
            _ => self.screenshot.to_rgba(),
        };
        let img = ColorImage::from_rgba_unmultiplied(
            [
                self.screenshot.width as usize,
                self.screenshot.height as usize,
            ],
            &rgba,
        );
        let tex = ctx.load_texture("desktop_snapshot", img, TextureOptions::NEAREST);
        self.texture = Some(tex.clone());
        tex
    }

    fn bounds_px(&self) -> (f32, f32) {
        (self.screenshot.width as f32, self.screenshot.height as f32)
    }

    fn screen_rect_to_image_local(&self, r: Rect) -> Option<Rect> {
        let img_bounds = Rect::new(
            0,
            0,
            self.screenshot.width as i32,
            self.screenshot.height as i32,
        );
        let shifted = Rect::new(
            r.x - self.desktop_rect.x,
            r.y - self.desktop_rect.y,
            r.width,
            r.height,
        );
        shifted.intersect(img_bounds)
    }

    fn image_px_to_screen_point(&self, px: (f32, f32)) -> Point {
        Point::new(
            self.desktop_rect.x + px.0.round() as i32,
            self.desktop_rect.y + px.1.round() as i32,
        )
    }

    fn has_active_inline_translations(&self) -> bool {
        self.inline_translate_overlay
            && self
                .inline_translations
                .iter()
                .any(|b| !b.translated_text.trim().is_empty())
    }

    fn cropped_annotated_image(&self, sel: Rect) -> std::result::Result<CapturedImage, String> {
        let mut base = self
            .screenshot
            .crop(sel)
            .map_err(|e| format!("裁剪失败: {e}"))?;
        if self.has_active_inline_translations() {
            base = bake_inline_translations_into_image(&base, &self.inline_translations);
        }
        let mut rendered = render_annotations(&base, self.annotations.items());
        if self.beautify.enabled {
            rendered = beautify_image(&rendered, &self.beautify);
        } else if self.rounded_crop {
            rendered = apply_rounded_corners(&rendered, 12);
        }
        if self.watermark.enabled {
            rendered = apply_watermark(&rendered, &self.watermark);
        }
        Ok(rendered)
    }

    fn build_pin_action(&self, sel: Rect) -> std::result::Result<SnipAction, String> {
        let image = self.cropped_annotated_image(sel)?;
        let screen_rect = Rect::new(
            self.desktop_rect.x + sel.x,
            self.desktop_rect.y + sel.y,
            sel.width,
            sel.height,
        );
        let ocr_result = if self.has_active_inline_translations() {
            None
        } else {
            match &self.ocr_state {
                OcrState::Ready { result, .. } => Some(result.clone()),
                _ => None,
            }
        };
        Ok(SnipAction::PinImage {
            image,
            screen_rect,
            ocr_result,
        })
    }

    fn spawn_hosted_pin(&mut self, ctx: &egui::Context, opts: PinWindowOptions) -> Arc<AtomicU8> {
        let was_empty = self.hosted_pins.is_empty();
        self.dormant_idle_since = None;
        self.next_pin_id = self.next_pin_id.wrapping_add(1).max(1);
        let pin_id = self.next_pin_id;
        let title = format!("闪贴 · 贴图 #{pin_id}");
        let viewport_id = egui::ViewportId::from_hash_of(("hosted_pin", pin_id));
        let dpi_scale = theme::system_dpi_scale();
        let init_w = opts.image.width.max(48) as f32;
        let init_h = opts.image.height.max(48) as f32;
        let mut builder = egui::ViewportBuilder::default()
            .with_title(&title)
            .with_icon(crate::icons::app_icon_data())
            .with_decorations(false)
            .with_always_on_top()
            .with_taskbar(false)
            .with_drag_and_drop(false)
            .with_resizable(false)
            .with_inner_size([init_w / dpi_scale, init_h / dpi_scale]);
        if let Some((x, y)) = opts.initial_screen_pos {
            builder = builder.with_position([x as f32 / dpi_scale, y as f32 / dpi_scale]);
        }
        let painted_frames = Arc::new(AtomicU8::new(0));
        let pin = PinInstance::new_hosted(pin_id, title, opts, Arc::clone(&painted_frames));
        self.hosted_pins.push(HostedPin {
            viewport_id,
            builder,
            state: Arc::new(Mutex::new(pin)),
        });

        // When spawning a Pin from a dormant root with no active child viewports yet,
        // briefly mark the cloaked -32000,-32000 root visible for 1 pass so `eframe`
        // enters `ui()` and registers the deferred Pin viewport into `ctx.viewports`.
        if self.dormant && was_empty {
            self.host_window_hidden = false;
            self.dormant_frames_rendered = 0;
            if let Some(h) = self.hwnd {
                theme::set_window_cloaked(h, true);
            }
            ctx.send_viewport_cmd(ViewportCommand::Visible(true));
        }
        ctx.request_repaint();
        painted_frames
    }

    fn toggle_pin_group(&mut self, group: u8) {
        let slot = (group as usize).min(4);
        self.group_hidden[slot] = !self.group_hidden[slot];
        let hidden = self.group_hidden[slot];
        for pin in &self.hosted_pins {
            if let Ok(mut guard) = pin.state.lock() {
                if group == 0 || guard.group() == group {
                    guard.set_group_hidden(hidden);
                }
            }
        }
    }

    fn render_hosted_pins(&mut self, ctx: &egui::Context) {
        if self.hosted_pins.is_empty() {
            return;
        }
        let mut toggle_groups = Vec::new();
        self.hosted_pins.retain(|pin| {
            if let Ok(mut guard) = pin.state.lock() {
                if let Some(g) = guard.take_toggle_group_request() {
                    toggle_groups.push(g);
                }
                if guard.wants_close() {
                    let (image, pos, note_text, group) = guard.snapshot_for_restore();
                    if self.closed_pins.len() >= 4 {
                        self.closed_pins.pop_front();
                    }
                    self.closed_pins.push_back(ClosedPinSnapshot {
                        image,
                        pos,
                        note_text,
                        group,
                    });
                    guard.close_window();
                    return false;
                }
            }
            true
        });
        if self.hosted_pins.is_empty() && self.dormant {
            self.dormant_idle_since.get_or_insert_with(Instant::now);
            theme::trim_process_working_set();
        }
        for g in toggle_groups {
            self.toggle_pin_group(g);
        }
        for pin in &self.hosted_pins {
            let state_cb = Arc::clone(&pin.state);
            ctx.show_viewport_deferred(pin.viewport_id, pin.builder.clone(), move |ui, _class| {
                if let Ok(mut guard) = state_cb.lock() {
                    guard.run_ui(ui);
                }
            });
        }
    }

    fn hide_host_dormant(&mut self, ctx: &egui::Context) {
        if self.host_window_hidden {
            return;
        }
        self.host_window_hidden = true;
        if let Some(hwnd) = self.hwnd {
            unsafe {
                let _ = ShowWindow(hwnd, SW_HIDE);
                let _ = SetWindowPos(
                    hwnd,
                    Some(HWND_NOTOPMOST),
                    -32000,
                    -32000,
                    16,
                    16,
                    SWP_NOACTIVATE | SWP_HIDEWINDOW,
                );
            }
        }
        ctx.send_viewport_cmd(ViewportCommand::MousePassthrough(true));
        ctx.send_viewport_cmd(ViewportCommand::WindowLevel(WindowLevel::Normal));
        ctx.send_viewport_cmd(ViewportCommand::Visible(false));
    }

    fn poll_host_signal(&mut self, ctx: &egui::Context) -> bool {
        let mut woke_snip = false;
        while let Some(sig) = self.host_rx.as_ref().map(|rx| rx.try_recv()) {
            match sig {
                Ok(HostSignal::Quit) | Err(TryRecvError::Disconnected) => {
                    for pin in &self.hosted_pins {
                        if let Ok(guard) = pin.state.lock() {
                            guard.close_window();
                        }
                    }
                    self.hosted_pins.clear();
                    ctx.send_viewport_cmd(ViewportCommand::Close);
                    return false;
                }
                Ok(HostSignal::SpawnPin(opts)) => {
                    let _ = self.spawn_hosted_pin(ctx, *opts);
                }
                Ok(HostSignal::TogglePinGroup(group)) => {
                    self.toggle_pin_group(group);
                    ctx.request_repaint();
                }
                Ok(HostSignal::RestoreLastPin) => {
                    if let (Some(snap), Some(cb)) =
                        (self.closed_pins.pop_back(), self.host_pin_callbacks.clone())
                    {
                        let opts = PinWindowOptions {
                            image: snap.image,
                            initial_screen_pos: snap.pos,
                            initial_ocr: None,
                            ocr_engine: cb.ocr_engine,
                            auto_ocr: cb.auto_ocr,
                            on_copy_image: cb.on_copy_image,
                            on_copy_text: cb.on_copy_text,
                            on_save_image: cb.on_save_image,
                            on_save_as: cb.on_save_as,
                            on_translate_text: cb.on_translate_text,
                            on_translate_stream: cb.on_translate_stream,
                            ready_event_name: None,
                            initial_note_text: snap.note_text,
                            initial_group: snap.group,
                            default_watermark: self.default_watermark.clone(),
                            on_render_note_image: cb.on_render_note_image,
                        };
                        let _ = self.spawn_hosted_pin(ctx, opts);
                        ctx.request_repaint();
                    }
                }
                Ok(HostSignal::Trigger(trig)) => {
                    self.screenshot = Arc::new(trig.screenshot);
                    self.preconverted_rgba = trig.preconverted_rgba;
                    self.desktop_rect = trig.desktop_rect;
                    self.auto_ocr = trig.auto_ocr;
                    self.ocr_engine = trig.ocr_engine;
                    self.on_translate_text = trig.on_translate_text;
                    self.on_translate_stream = trig.on_translate_stream;
                    self.last_rect = trig.last_rect;
                    self.default_watermark = trig.default_watermark.clone();
                    self.watermark = trig.default_watermark;
                    self.detector.snapshot_desktop();
                    self.texture = None;
                    self.clear_selection_extras();
                    self.mode = SelectionMode::Hovering;
                    self.selected_rect = None;
                    self.hovered_region = None;
                    self.hovered_label.clear();
                    self.last_hover_px = None;
                    self.active_tool = None;
                    self.status_note = None;
                    self.dormant = false;
                    self.dormant_idle_since = None;
                    self.host_window_hidden = false;
                    self.applied_bounds = true;
                    self.wake_reveal_frames = 0;
                    self.pin_handoff = None;
                    self.opened_at = Instant::now();
                    self.armed_for_input = false;
                    self.press_origin_px = None;
                    self.auto_translate_after_ocr = false;
                    self.ocr_card_epoch = self.ocr_card_epoch.wrapping_add(1);
                    let _ = self.ensure_texture(ctx);
                    if let Some(hwnd) = self.hwnd {
                        theme::set_window_cloaked(hwnd, true);
                    }
                    ctx.send_viewport_cmd(ViewportCommand::MousePassthrough(false));
                    ctx.send_viewport_cmd(ViewportCommand::WindowLevel(WindowLevel::AlwaysOnTop));
                    ctx.send_viewport_cmd(ViewportCommand::Visible(true));
                    ctx.send_viewport_cmd(ViewportCommand::Focus);
                    if let Some(hwnd) = self.hwnd {
                        unsafe {
                            let _ = SetWindowPos(
                                hwnd,
                                Some(HWND_TOPMOST),
                                self.desktop_rect.x,
                                self.desktop_rect.y,
                                self.desktop_rect.width,
                                self.desktop_rect.height,
                                SWP_SHOWWINDOW,
                            );
                            let _ = ShowWindow(hwnd, SW_SHOW);
                        }
                    }
                    ctx.request_repaint();
                    woke_snip = true;
                }
                Err(TryRecvError::Empty) => break,
            }
        }
        woke_snip
    }

    fn finish_host_to_dormant(&mut self, ctx: &egui::Context) {
        self.hide_host_dormant(ctx);
        self.dormant = true;
        self.dormant_frames_rendered = 2;
        self.wake_reveal_frames = 2;
        self.texture = None;
        self.preconverted_rgba = None;
        self.clear_selection_extras();
        self.mode = SelectionMode::Hovering;
        self.selected_rect = None;
        self.hovered_region = None;
        self.hovered_label.clear();
        self.visual_parent_rect = None;
        self.last_hover_px = None;
        self.active_tool = None;
        self.status_note = None;
        if let Ok(dummy) = CapturedImage::new_filled(1, 1, [0, 0, 0, 255]) {
            self.screenshot = Arc::new(dummy);
        }
        if self.hosted_pins.is_empty() {
            self.dormant_idle_since = Some(Instant::now());
            theme::trim_process_working_set();
        } else {
            self.dormant_idle_since = None;
        }
    }

    fn finish_with(&mut self, ctx: &egui::Context, action: SnipAction) {
        if self.host_mode {
            if let SnipAction::PinImage {
                image,
                screen_rect,
                ocr_result,
            } = action
            {
                if let Some(cb) = self.host_pin_callbacks.clone() {
                    let opts = PinWindowOptions {
                        image: image.clone(),
                        initial_screen_pos: Some((screen_rect.x, screen_rect.y)),
                        initial_ocr: ocr_result.clone(),
                        ocr_engine: cb.ocr_engine.clone(),
                        auto_ocr: cb.auto_ocr && ocr_result.is_none(),
                        on_copy_image: cb.on_copy_image,
                        on_copy_text: cb.on_copy_text,
                        on_save_image: cb.on_save_image,
                        on_save_as: cb.on_save_as,
                        on_translate_text: cb.on_translate_text,
                        on_translate_stream: cb.on_translate_stream,
                        ready_event_name: None,
                        initial_note_text: None,
                        initial_group: 1,
                        default_watermark: self.default_watermark.clone(),
                        on_render_note_image: cb.on_render_note_image,
                    };
                    let painted = self.spawn_hosted_pin(ctx, opts);
                    self.pin_handoff = Some((painted, Instant::now()));
                }

                if let Some(cb) = &self.host_on_complete {
                    let cb = Arc::clone(cb);
                    let action_bg = SnipAction::PinImage {
                        image,
                        screen_rect,
                        ocr_result,
                    };
                    thread::spawn(move || cb(action_bg));
                }
                ctx.request_repaint();
                return;
            }

            self.finish_host_to_dormant(ctx);
            if let Some(cb) = &self.host_on_complete {
                let cb = Arc::clone(cb);
                thread::spawn(move || cb(action));
            }
            return;
        }

        if let Ok(mut guard) = self.outcome.lock() {
            *guard = action;
        }
        ctx.send_viewport_cmd(ViewportCommand::Close);
    }

    fn sel_screen_rect(&self, sel: Rect) -> Rect {
        Rect::new(
            self.desktop_rect.x + sel.x,
            self.desktop_rect.y + sel.y,
            sel.width,
            sel.height,
        )
    }

    fn clear_selection_extras(&mut self) {
        self.ocr_state = OcrState::Idle;
        self.ocr_rx = None;
        self.ocr_dragging_start = None;
        self.ocr_selected_span = SelectedOcrSpan::default();
        self.show_ocr_drawer = false;
        self.auto_translate_after_ocr = false;
        self.pending_auto_redact = false;
        self.show_effects_popover = false;
        self.ocr_card_epoch = self.ocr_card_epoch.wrapping_add(1);
        self.translate_state = TranslateState::Idle;
        self.translate_rx = None;
        self.inline_translate_overlay = false;
        self.inline_translations.clear();
        self.inline_tr_rx = None;
        self.inline_tr_running = false;
        self.inline_tr_done = 0;
        self.inline_tr_total = 0;
        self.qr_results.clear();
        self.qr_rx = None;
        self.annotations.clear();
        self.draft_annotation = None;
        self.pending_text = None;
        self.selected_annotation = None;
        self.dragging_annotation = None;
        self.dragging_handle = None;
        self.ann_context = None;
        self.effect_preview = None;
    }

    fn trigger_translate(&mut self, ctx: &egui::Context, text: String) {
        if self.on_translate_stream.is_none() && self.on_translate_text.is_none() {
            self.translate_state =
                TranslateState::Error("未配置翻译接口，请在「设置 -> OCR 与翻译」中填写".into());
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
        self.translate_state = TranslateState::Running(String::new());
        thread::spawn(move || {
            if let Some(cb) = stream_cb {
                let mut on_delta = |piece: &str| {
                    if !piece.is_empty() {
                        let _ = tx.send(TranslateStreamMsg::Delta(piece.to_string()));
                        ctx_repaint.request_repaint();
                    }
                };
                match cb(&text, &mut on_delta) {
                    Ok(full) => {
                        let _ = tx.send(TranslateStreamMsg::Done(full));
                    }
                    Err(e) => {
                        let _ = tx.send(TranslateStreamMsg::Err(e.to_string()));
                    }
                }
            } else if let Some(cb) = fallback_cb {
                match cb(&text) {
                    Ok(full) => {
                        let _ = tx.send(TranslateStreamMsg::Done(full));
                    }
                    Err(e) => {
                        let _ = tx.send(TranslateStreamMsg::Err(e.to_string()));
                    }
                }
            }
            ctx_repaint.request_repaint();
        });
    }

    fn trigger_ocr_and_translate(&mut self, ctx: &egui::Context) {
        self.show_ocr_drawer = true;
        if let OcrState::Ready { editable_text, .. } = &self.ocr_state {
            let text = editable_text.clone();
            self.trigger_translate(ctx, text);
            return;
        }
        self.auto_translate_after_ocr = true;
        if !matches!(self.ocr_state, OcrState::Running { .. }) {
            self.trigger_ocr(ctx);
        }
    }

    fn poll_translate_result(&mut self) {
        if let Some(rx) = self.translate_rx.take() {
            let mut finished = false;
            while let Ok(msg) = rx.try_recv() {
                match msg {
                    TranslateStreamMsg::Delta(piece) => {
                        if let TranslateState::Running(buf) = &mut self.translate_state {
                            buf.push_str(&piece);
                        } else {
                            self.translate_state = TranslateState::Running(piece);
                        }
                    }
                    TranslateStreamMsg::Done(full) => {
                        self.translate_state = TranslateState::Ready(full);
                        finished = true;
                        break;
                    }
                    TranslateStreamMsg::Err(e) => {
                        self.translate_state = TranslateState::Error(e);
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
                            self.show_ocr_drawer = false;
                        }
                        finished = true;
                        break;
                    }
                    InlineTranslateEvent::Error(e) => {
                        self.inline_tr_running = false;
                        self.inline_translate_overlay = false;
                        self.translate_state = TranslateState::Error(e);
                        self.show_ocr_drawer = true;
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
                self.show_ocr_drawer = false;
            }
            return;
        }
        if self.on_translate_stream.is_none() && self.on_translate_text.is_none() {
            self.translate_state =
                TranslateState::Error("未配置翻译接口，请在「设置 -> OCR 与翻译」中填写".into());
            self.show_ocr_drawer = true;
            return;
        }
        let Some(sel) = self.selected_rect else {
            return;
        };
        let Ok(cropped) = self.screenshot.crop(sel) else {
            return;
        };
        let OcrState::Ready { result, .. } = &self.ocr_state else {
            return;
        };
        let blocks = group_ocr_lines_into_blocks(&result.lines, &cropped);
        if blocks.is_empty() {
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
        self.show_ocr_drawer = false;
        thread::spawn(move || {
            translate_blocks_streaming(stream_cb.as_ref(), fallback_cb.as_ref(), blocks, |ev| {
                let _ = tx.send(ev);
                ctx_repaint.request_repaint();
            });
            ctx_repaint.request_repaint();
        });
    }

    fn trigger_qr_scan(&mut self, ctx: &egui::Context) {
        let Some(sel) = self.selected_rect else {
            return;
        };
        let Ok(cropped) = self.screenshot.crop(sel) else {
            return;
        };
        let (tx, rx) = mpsc::channel();
        let ctx_repaint = ctx.clone();
        self.qr_rx = Some(rx);
        self.qr_results.clear();
        thread::spawn(move || {
            let codes = detect_qr_codes(&cropped);
            let _ = tx.send(codes);
            ctx_repaint.request_repaint();
        });
    }

    fn poll_qr_result(&mut self) {
        if let Some(rx) = &self.qr_rx {
            if let Ok(codes) = rx.try_recv() {
                self.qr_results = codes;
                self.qr_rx = None;
            }
        }
    }

    fn apply_auto_redact_from_result(&mut self, result: &OcrResult) -> usize {
        let hits = detect_sensitive_boxes(result);
        for hit in &hits {
            self.annotations.push(AnnotationItem {
                color: RgbaColor::PALETTE[0],
                stroke_px: 3.0,
                dashed: false,
                shadow: false,
                shape: AnnotationShape::Mosaic {
                    rect: hit.rect,
                    block_size: 10,
                },
            });
        }
        hits.len()
    }

    fn trigger_auto_redact(&mut self, ctx: &egui::Context) {
        if let OcrState::Ready { result, .. } = &self.ocr_state {
            let res_clone = result.clone();
            let count = self.apply_auto_redact_from_result(&res_clone);
            self.status_note = Some(if count > 0 {
                format!("已自动打码 {count} 处敏感信息（Ctrl+Z 可撤销）")
            } else {
                "未检测到密钥 / 手机号 / 邮箱 / 身份证等敏感信息".to_string()
            });
            return;
        }
        self.pending_auto_redact = true;
        self.status_note = Some("正在扫描并自动打码敏感信息...".to_string());
        if !matches!(self.ocr_state, OcrState::Running { .. }) {
            self.trigger_ocr(ctx);
        }
    }

    fn enter_selected_mode(&mut self, ctx: &egui::Context) {
        self.mode = SelectionMode::Selected;
        self.trigger_qr_scan(ctx);
        if self.auto_ocr {
            self.trigger_ocr(ctx);
        }
    }

    fn trigger_ocr(&mut self, ctx: &egui::Context) {
        let Some(sel) = self.selected_rect else {
            return;
        };
        let Some(engine) = self.ocr_engine.clone() else {
            self.ocr_state = OcrState::Error("OCR 引擎未配置".into());
            return;
        };

        let cropped = match self.screenshot.crop(sel) {
            Ok(img) => img,
            Err(e) => {
                self.ocr_state = OcrState::Error(format!("裁剪选区失败: {e}"));
                return;
            }
        };

        let (tx, rx) = mpsc::channel();
        let ctx_repaint = ctx.clone();
        self.ocr_rx = Some(rx);
        self.ocr_state = OcrState::Running {
            started_at: Instant::now(),
        };
        self.ocr_dragging_start = None;
        self.ocr_selected_span = SelectedOcrSpan::default();
        self.status_note = None;

        thread::spawn(move || {
            let t0 = Instant::now();
            let res = engine.recognize(&cropped).map_err(|e| e.to_string());
            let elapsed_ms = t0.elapsed().as_millis();
            let _ = tx.send((res, elapsed_ms));
            ctx_repaint.request_repaint();
        });
    }

    fn poll_ocr_result(&mut self, ctx: &egui::Context) {
        let Some(rx) = &self.ocr_rx else {
            return;
        };
        if let Ok((res, elapsed_ms)) = rx.try_recv() {
            self.ocr_rx = None;
            match res {
                Ok(result) => {
                    let editable_text = result.text.clone();
                    let tr_src = editable_text.clone();
                    let pending_redact = self.pending_auto_redact;
                    self.pending_auto_redact = false;
                    let redact_count = if pending_redact {
                        self.apply_auto_redact_from_result(&result)
                    } else {
                        0
                    };
                    self.ocr_state = OcrState::Ready {
                        result,
                        elapsed_ms,
                        editable_text,
                    };
                    if pending_redact {
                        self.status_note = Some(if redact_count > 0 {
                            format!("已自动打码 {redact_count} 处敏感信息（Ctrl+Z 可撤销）")
                        } else {
                            "未检测到密钥 / 手机号 / 邮箱 / 身份证等敏感信息".to_string()
                        });
                    } else {
                        self.show_ocr_drawer = true;
                    }
                    if self.auto_translate_after_ocr {
                        self.auto_translate_after_ocr = false;
                        self.trigger_translate(ctx, tr_src);
                    }
                }
                Err(msg) => {
                    self.auto_translate_after_ocr = false;
                    self.pending_auto_redact = false;
                    self.ocr_state = OcrState::Error(msg);
                }
            }
        }
    }

    fn handle_shortcuts(&mut self, ctx: &egui::Context, ptr_px: Option<(f32, f32)>) {
        let (
            esc,
            enter,
            del,
            back,
            key_c,
            key_g,
            key_l,
            key_p,
            key_r,
            key_s,
            key_t,
            key_y,
            key_z,
            arr_l,
            arr_r,
            arr_u,
            arr_d,
            ctrl,
            shift,
        ) = ctx.input(|i| {
            (
                i.key_pressed(Key::Escape),
                i.key_pressed(Key::Enter),
                i.key_pressed(Key::Delete),
                i.key_pressed(Key::Backspace),
                i.key_pressed(Key::C),
                i.key_pressed(Key::G),
                i.key_pressed(Key::L),
                i.key_pressed(Key::P),
                i.key_pressed(Key::R),
                i.key_pressed(Key::S),
                i.key_pressed(Key::T),
                i.key_pressed(Key::Y),
                i.key_pressed(Key::Z),
                i.key_pressed(Key::ArrowLeft),
                i.key_pressed(Key::ArrowRight),
                i.key_pressed(Key::ArrowUp),
                i.key_pressed(Key::ArrowDown),
                i.modifiers.ctrl,
                i.modifiers.shift,
            )
        });

        if self.mode == SelectionMode::Hovering {
            if shift && !self.prev_shift_down {
                self.color_format = self.color_format.next();
            }
            self.prev_shift_down = shift;
        } else {
            self.prev_shift_down = shift;
        }

        if self.pending_text.is_some() {
            return;
        }

        if esc {
            if self.active_tool.is_some()
                || self.draft_annotation.is_some()
                || self.selected_annotation.is_some()
            {
                self.active_tool = None;
                self.draft_annotation = None;
                self.selected_annotation = None;
                self.dragging_annotation = None;
                self.dragging_handle = None;
                return;
            }
            self.finish_with(ctx, SnipAction::Cancelled);
            return;
        }

        if self.mode == SelectionMode::Hovering {
            if key_c && !ctrl {
                if let Some((px, py)) = ptr_px {
                    let ix = (px.floor() as i32).clamp(0, self.screenshot.width as i32 - 1) as u32;
                    let iy = (py.floor() as i32).clamp(0, self.screenshot.height as i32 - 1) as u32;
                    if let Some(val) =
                        format_pixel_color(&self.screenshot, ix, iy, self.color_format)
                    {
                        self.finish_with(ctx, SnipAction::CopyColor(val));
                        return;
                    }
                }
            }
            if key_r && !ctrl {
                if let Some(prev) = self.last_rect {
                    let bounds = Rect::new(
                        0,
                        0,
                        self.screenshot.width as i32,
                        self.screenshot.height as i32,
                    );
                    if let Some(clamped) = prev.intersect(bounds) {
                        if clamped.width >= 4 && clamped.height >= 4 {
                            self.selected_rect = Some(clamped);
                            self.enter_selected_mode(ctx);
                            return;
                        }
                    }
                }
            }
        }

        if let Some(sel) = self.selected_rect {
            let wants_kb = ctx.egui_wants_keyboard_input();
            if !wants_kb && (arr_l || arr_r || arr_u || arr_d) {
                let step = if ctrl && !shift { 10.0 } else { 1.0 };
                let dx = if arr_l {
                    -step
                } else if arr_r {
                    step
                } else {
                    0.0
                };
                let dy = if arr_u {
                    -step
                } else if arr_d {
                    step
                } else {
                    0.0
                };
                let handle = if shift {
                    ResizeHandle::BottomRight
                } else {
                    ResizeHandle::Move
                };
                let (bw, bh) = self.bounds_px();
                let next_sel = apply_resize_handle(sel, handle, (dx, dy), bw, bh);
                self.selected_rect = Some(next_sel);
                self.trigger_qr_scan(ctx);
                return;
            }
            if !wants_kb && (del || back) {
                if let Some(idx) = self.selected_annotation.take() {
                    self.annotations.remove_at(idx);
                    self.dragging_annotation = None;
                    self.dragging_handle = None;
                    return;
                }
            }
            if ctrl && !wants_kb && key_z && !shift {
                self.annotations.undo();
                self.selected_annotation = None;
                return;
            }
            if ctrl && !wants_kb && (key_y || (key_z && shift)) {
                self.annotations.redo();
                self.selected_annotation = None;
                return;
            }
            if !wants_kb && ctrl && key_c && !self.ocr_selected_span.text.is_empty() {
                self.finish_with(
                    ctx,
                    SnipAction::CopyText(self.ocr_selected_span.text.clone()),
                );
                return;
            }
            if !wants_kb && (enter || (ctrl && key_c)) {
                if let Ok(image) = self.cropped_annotated_image(sel) {
                    let screen_rect = self.sel_screen_rect(sel);
                    self.finish_with(ctx, SnipAction::CopyImage { image, screen_rect });
                    return;
                }
            }
            if key_p && !ctrl && !wants_kb {
                if let Ok(action) = self.build_pin_action(sel) {
                    self.finish_with(ctx, action);
                    return;
                }
            }
            if key_l && !ctrl && !wants_kb {
                let screen_rect = self.sel_screen_rect(sel);
                self.finish_with(ctx, SnipAction::StartScroll { screen_rect });
                return;
            }
            if key_g && !ctrl && !wants_kb {
                let screen_rect = self.sel_screen_rect(sel);
                self.finish_with(ctx, SnipAction::StartRecord { screen_rect });
                return;
            }
            if ctrl && key_s {
                if let Ok(image) = self.cropped_annotated_image(sel) {
                    let screen_rect = self.sel_screen_rect(sel);
                    self.finish_with(ctx, SnipAction::SaveImage { image, screen_rect });
                    return;
                }
            }
            if key_t && !wants_kb {
                self.trigger_ocr(ctx);
                return;
            }
            if key_y && !ctrl && !wants_kb {
                self.trigger_ocr_and_translate(ctx);
            }
        }
    }

    fn draw_scrim_and_cutout(
        &self,
        painter: &egui::Painter,
        viewport_rect: EguiRect,
        cutout_px: Option<Rect>,
        eff_ppp_x: f32,
        eff_ppp_y: f32,
        is_selected: bool,
    ) {
        let scrim = Color32::from_rgba_unmultiplied(0, 0, 0, 118);
        let Some(rect) = cutout_px else {
            painter.rect_filled(viewport_rect, CornerRadius::ZERO, scrim);
            return;
        };

        let c =
            rect_px_to_egui_in(rect, viewport_rect, eff_ppp_x, eff_ppp_y).intersect(viewport_rect);
        // 4 dark rectangles around the bright cutout.
        if c.top() > viewport_rect.top() {
            painter.rect_filled(
                EguiRect::from_min_max(viewport_rect.min, Pos2::new(viewport_rect.max.x, c.top())),
                CornerRadius::ZERO,
                scrim,
            );
        }
        if c.bottom() < viewport_rect.bottom() {
            painter.rect_filled(
                EguiRect::from_min_max(
                    Pos2::new(viewport_rect.min.x, c.bottom()),
                    viewport_rect.max,
                ),
                CornerRadius::ZERO,
                scrim,
            );
        }
        if c.left() > viewport_rect.left() {
            painter.rect_filled(
                EguiRect::from_min_max(
                    Pos2::new(viewport_rect.min.x, c.top()),
                    Pos2::new(c.left(), c.bottom()),
                ),
                CornerRadius::ZERO,
                scrim,
            );
        }
        if c.right() < viewport_rect.right() {
            painter.rect_filled(
                EguiRect::from_min_max(
                    Pos2::new(c.right(), c.top()),
                    Pos2::new(viewport_rect.max.x, c.bottom()),
                ),
                CornerRadius::ZERO,
                scrim,
            );
        }

        let border_color = theme::ACCENT;
        painter.rect_stroke(
            c,
            CornerRadius::ZERO,
            Stroke::new(1.0, Color32::from_rgba_unmultiplied(255, 255, 255, 190)),
            StrokeKind::Outside,
        );
        painter.rect_stroke(
            c,
            CornerRadius::ZERO,
            Stroke::new(1.5, border_color),
            StrokeKind::Inside,
        );

        if is_selected {
            let handle_fill = Color32::WHITE;
            let handle_stroke = Stroke::new(1.6, border_color);
            for handle in ALL_CORNER_AND_EDGE_HANDLES {
                let hp = handle_pos_logical(c, handle);
                painter.circle_filled(hp, 4.3, handle_fill);
                painter.circle_stroke(hp, 4.3, handle_stroke);
            }
        }

        // Dimension badge above cutout.
        let badge_text = if !is_selected && !self.hovered_label.is_empty() {
            format!("{} × {} · {}", rect.width, rect.height, self.hovered_label)
        } else {
            format!("{} × {}", rect.width, rect.height)
        };
        let badge_pos = Pos2::new(c.left(), (c.top() - 26.0).max(6.0));
        let galley = painter.layout_no_wrap(badge_text, FontId::proportional(11.5), Color32::WHITE);
        let bg = EguiRect::from_min_size(badge_pos, galley.size() + Vec2::new(14.0, 6.0));
        painter.rect_filled(bg, CornerRadius::same(6), theme::HUD_DARK_BG);
        painter.rect_stroke(
            bg,
            CornerRadius::same(6),
            Stroke::new(1.0, theme::HUD_DARK_BORDER),
            StrokeKind::Inside,
        );
        painter.galley(badge_pos + Vec2::new(7.0, 3.0), galley, Color32::WHITE);
    }

    fn draw_magnifier(
        &self,
        painter: &egui::Painter,
        tex: &TextureHandle,
        viewport_rect: EguiRect,
        ptr_logical: Pos2,
        ptr_px: (f32, f32),
    ) {
        let loupe_size = 132.0_f32;
        let footer_h = 44.0_f32;
        let pad = 6.0_f32;
        let card_w = loupe_size + pad * 2.0;
        let card_h = loupe_size + footer_h + pad * 2.0;
        let offset = Vec2::new(18.0, 18.0);

        let mut origin = ptr_logical + offset;
        if origin.x + card_w + 8.0 > viewport_rect.right() {
            origin.x = ptr_logical.x - card_w - offset.x;
        }
        if origin.y + card_h + 8.0 > viewport_rect.bottom() {
            origin.y = ptr_logical.y - card_h - offset.y;
        }
        origin.x = origin.x.max(6.0);
        origin.y = origin.y.max(6.0);

        let box_rect = EguiRect::from_min_size(origin, Vec2::new(card_w, card_h));
        let zoom_rect = EguiRect::from_min_size(origin + Vec2::splat(pad), Vec2::splat(loupe_size));

        painter.rect_filled(
            box_rect.translate(Vec2::new(0.0, 3.0)),
            CornerRadius::same(10),
            Color32::from_rgba_unmultiplied(15, 23, 42, 36),
        );
        painter.rect_filled(box_rect, CornerRadius::same(10), theme::SURFACE_FLOAT);
        painter.rect_stroke(
            box_rect,
            CornerRadius::same(10),
            Stroke::new(1.0, theme::BORDER_FLOAT),
            StrokeKind::Inside,
        );

        let img_w = self.screenshot.width as f32;
        let img_h = self.screenshot.height as f32;
        let half_patch = 8.0_f32; // 16x16 pixel window -> ~8x zoom in 132px box
        let u0 = ((ptr_px.0 - half_patch) / img_w).clamp(0.0, 1.0);
        let v0 = ((ptr_px.1 - half_patch) / img_h).clamp(0.0, 1.0);
        let u1 = ((ptr_px.0 + half_patch) / img_w).clamp(0.0, 1.0);
        let v1 = ((ptr_px.1 + half_patch) / img_h).clamp(0.0, 1.0);

        painter.image(
            tex.id(),
            zoom_rect,
            EguiRect::from_min_max(Pos2::new(u0, v0), Pos2::new(u1, v1)),
            Color32::WHITE,
        );

        let center = zoom_rect.center();
        let cross_stroke = Stroke::new(1.0, theme::ACCENT_RING);
        painter.line_segment(
            [
                Pos2::new(zoom_rect.left(), center.y),
                Pos2::new(zoom_rect.right(), center.y),
            ],
            cross_stroke,
        );
        painter.line_segment(
            [
                Pos2::new(center.x, zoom_rect.top()),
                Pos2::new(center.x, zoom_rect.bottom()),
            ],
            cross_stroke,
        );
        painter.rect_stroke(
            EguiRect::from_center_size(center, Vec2::splat(8.0)),
            CornerRadius::ZERO,
            Stroke::new(1.2, theme::ACCENT),
            StrokeKind::Outside,
        );
        painter.rect_stroke(
            zoom_rect,
            CornerRadius::same(5),
            Stroke::new(1.0, theme::BORDER_STRONG),
            StrokeKind::Inside,
        );

        let ix = (ptr_px.0.floor() as i32).clamp(0, self.screenshot.width as i32 - 1) as u32;
        let iy = (ptr_px.1.floor() as i32).clamp(0, self.screenshot.height as i32 - 1) as u32;
        let px_idx = ((iy * self.screenshot.width + ix) as usize) * 4;
        let sw_col = Color32::from_rgb(
            self.screenshot.bgra[px_idx + 2],
            self.screenshot.bgra[px_idx + 1],
            self.screenshot.bgra[px_idx],
        );
        let color_str = format_pixel_color(&self.screenshot, ix, iy, self.color_format)
            .unwrap_or_else(|| "#000000".into());

        let swatch_rect = EguiRect::from_min_size(
            Pos2::new(zoom_rect.left(), zoom_rect.bottom() + 9.0),
            Vec2::splat(20.0),
        );
        painter.rect_filled(swatch_rect, CornerRadius::same(5), sw_col);
        painter.rect_stroke(
            swatch_rect,
            CornerRadius::same(5),
            Stroke::new(1.0, theme::BORDER_STRONG),
            StrokeKind::Inside,
        );

        let text_x = swatch_rect.right() + 7.0;
        painter.text(
            Pos2::new(text_x, zoom_rect.bottom() + 6.0),
            Align2::LEFT_TOP,
            &color_str,
            FontId::monospace(10.5),
            theme::TEXT_PRIMARY,
        );
        painter.text(
            Pos2::new(text_x, zoom_rect.bottom() + 21.0),
            Align2::LEFT_TOP,
            format!("({ix},{iy}) · Shift({}) C复制", self.color_format.label()),
            FontId::proportional(9.5),
            theme::TEXT_MUTED,
        );
    }

    fn draw_ocr_boxes_and_panel(
        &mut self,
        ctx: &egui::Context,
        painter: &egui::Painter,
        viewport_rect: EguiRect,
        eff_ppp_x: f32,
        eff_ppp_y: f32,
    ) {
        let Some(sel) = self.selected_rect else {
            return;
        };
        let ppp = eff_ppp_x;
        let sel_logical = rect_px_to_egui_in(sel, viewport_rect, eff_ppp_x, eff_ppp_y);

        let peek_original = self.inline_translate_overlay
            && !self.inline_tr_running
            && !ctx.egui_wants_keyboard_input()
            && ctx.input(|i| i.key_down(Key::Space));

        if self.inline_translate_overlay && !self.inline_translations.is_empty() && !peek_original {
            paint_inline_translations(
                painter,
                sel_logical.min,
                1.0 / eff_ppp_x,
                1.0 / eff_ppp_y,
                sel_logical,
                &self.inline_translations,
            );
        }

        let hover_logical = ctx.input(|i| i.pointer.hover_pos());
        if let OcrState::Ready { result, .. } = &self.ocr_state {
            if !self.inline_translate_overlay {
                if let Some(hp) = hover_logical {
                    if sel_logical.contains(hp) && !ctx.is_pointer_over_egui() {
                        for line in &result.lines {
                            let lx = sel_logical.left() + line.rect.x / eff_ppp_x;
                            let ly = sel_logical.top() + line.rect.y / eff_ppp_y;
                            let lw = (line.rect.width / eff_ppp_x).max(4.0);
                            let lh = (line.rect.height / eff_ppp_y).max(4.0);
                            let box_rect =
                                EguiRect::from_min_size(Pos2::new(lx, ly), Vec2::new(lw, lh));
                            if box_rect.expand(4.0).contains(hp) {
                                painter.rect_stroke(
                                    box_rect,
                                    CornerRadius::same(2),
                                    Stroke::new(
                                        1.0,
                                        Color32::from_rgba_unmultiplied(217, 119, 6, 170),
                                    ),
                                    StrokeKind::Inside,
                                );
                                break;
                            }
                        }
                    }
                }
            }
            for &wr in &self.ocr_selected_span.word_rects {
                let lx = (sel.x as f32 + wr.x) / ppp;
                let ly = (sel.y as f32 + wr.y) / ppp;
                let lw = (wr.width / ppp).max(3.0);
                let lh = (wr.height / ppp).max(3.0);
                let box_rect = EguiRect::from_min_size(Pos2::new(lx, ly), Vec2::new(lw, lh));
                painter.rect_filled(
                    box_rect,
                    CornerRadius::same(2),
                    Color32::from_rgba_unmultiplied(37, 99, 235, 85),
                );
            }
        }

        if self.inline_translate_overlay && !self.show_ocr_drawer && sel_logical.width() >= 150.0 {
            let mut hide_inline = false;
            let mut open_card = false;
            let pill_pos = Pos2::new(
                sel_logical.left() + 8.0,
                (sel_logical.top() + 8.0).min((sel_logical.bottom() - 32.0).max(sel_logical.top())),
            );
            egui::Area::new(egui::Id::unique("snip_inline_tr_pill"))
                .fixed_pos(pill_pos)
                .order(egui::Order::Foreground)
                .show(ctx, |ui| {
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
                                hide_inline = true;
                            }
                            if theme::segmented_chip(ui, "展开卡片", false, true).clicked() {
                                open_card = true;
                            }
                        });
                    });
                });
            if hide_inline {
                self.inline_translate_overlay = false;
            }
            if open_card {
                self.show_ocr_drawer = true;
            }
        }

        let viewport = ctx.content_rect();
        let panel_x = if sel_logical.right() + 380.0 <= viewport.right() {
            sel_logical.right() + 12.0
        } else if sel_logical.left() - 372.0 >= viewport.left() + 8.0 {
            sel_logical.left() - 372.0
        } else {
            (sel_logical.left() + 12.0).clamp(12.0, (viewport.right() - 372.0).max(12.0))
        };
        let panel_y = sel_logical
            .top()
            .clamp(12.0, (viewport.bottom() - 380.0).max(12.0));

        let mut cancel_running = false;
        let mut clear_error = false;
        let mut retry_ocr = false;

        match &mut self.ocr_state {
            OcrState::Idle => {}
            OcrState::Running { started_at } => {
                ctx.request_repaint_after(Duration::from_millis(50));
                let secs = started_at.elapsed().as_secs_f32();
                egui::Area::new(egui::Id::unique((
                    "snip_ocr_result_card",
                    self.ocr_card_epoch,
                )))
                .movable(true)
                .constrain_to(viewport)
                .default_pos(Pos2::new(panel_x, panel_y))
                .order(egui::Order::Foreground)
                .show(ctx, |ui| {
                    theme::floating_card_frame().show(ui, |ui| {
                        ui.set_width(310.0);
                        ui.horizontal(|ui| {
                            ui.spinner();
                            ui.label(
                                egui::RichText::new(format!(
                                    "PP-OCRv6 正在识别文字... ({secs:.1}s)"
                                ))
                                .size(13.0)
                                .color(theme::TEXT_PRIMARY),
                            );
                            ui.with_layout(
                                egui::Layout::right_to_left(egui::Align::Center),
                                |ui| {
                                    if theme::styled_button(ui, "取消", ButtonTone::Secondary, true)
                                        .clicked()
                                    {
                                        cancel_running = true;
                                    }
                                },
                            );
                        });
                    });
                });
            }
            OcrState::Error(msg) => {
                let err = msg.clone();
                egui::Area::new(egui::Id::unique((
                    "snip_ocr_result_card",
                    self.ocr_card_epoch,
                )))
                .movable(true)
                .constrain_to(viewport)
                .default_pos(Pos2::new(panel_x, panel_y))
                .order(egui::Order::Foreground)
                .show(ctx, |ui| {
                    theme::floating_card_frame().show(ui, |ui| {
                        ui.set_width(330.0);
                        ui.label(theme::semibold("OCR 识别失败", 14.0, theme::TEXT_PRIMARY));
                        ui.add_space(4.0);
                        ui.colored_label(theme::DANGER, err);
                        ui.add_space(8.0);
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = 6.0;
                            if theme::styled_button(ui, "重新识别", ButtonTone::Primary, true)
                                .clicked()
                            {
                                retry_ocr = true;
                            }
                            if theme::styled_button(ui, "关闭", ButtonTone::Secondary, true)
                                .clicked()
                            {
                                clear_error = true;
                            }
                        });
                    });
                });
            }
            OcrState::Ready {
                result,
                elapsed_ms,
                editable_text,
            } => {
                let mut action_to_finish: Option<SnipAction> = None;
                let mut rerun_ocr = false;

                let bar_w = 665.0_f32;
                let bar_x = sel_logical
                    .left()
                    .clamp(8.0, (viewport.right() - bar_w - 8.0).max(8.0));
                let bar_y = if sel_logical.top() >= 48.0 {
                    sel_logical.top() - 42.0
                } else {
                    (sel_logical.top() + 8.0).min(viewport.bottom() - 128.0)
                };

                let selected_word_txt = self.ocr_selected_span.text.clone();
                let has_word_sel = !selected_word_txt.is_empty();
                let para_txt = format_ocr_paragraphs(&result.lines);
                let tsv_txt = format_ocr_table_tsv(&result.lines);
                let mut bar_translate_req: Option<String> = None;
                let mut toggle_inline_tr = false;

                egui::Area::new(egui::Id::unique("snip_ocr_bar"))
                    .fixed_pos(Pos2::new(bar_x, bar_y))
                    .order(egui::Order::Foreground)
                    .show(ctx, |ui| {
                        theme::floating_bar_frame().show(ui, |ui| {
                            ui.horizontal(|ui| {
                                ui.spacing_mut().item_spacing.x = 5.0;
                                theme::status_pill(
                                    ui,
                                    &format!("{}行 · {}ms", result.lines.len(), elapsed_ms),
                                    theme::ACCENT,
                                    theme::ACCENT_SOFT,
                                );
                                theme::vertical_divider(ui, 18.0);
                                if action_pill_button(
                                    ui,
                                    IconKind::Check,
                                    &format!("选中 ({})", selected_word_txt.chars().count()),
                                    has_word_sel,
                                    has_word_sel,
                                )
                                .on_hover_text("直接在选区文字上拖拽即可划词")
                                .clicked()
                                {
                                    action_to_finish =
                                        Some(SnipAction::CopyText(selected_word_txt.clone()));
                                }
                                if action_pill_button(
                                    ui,
                                    IconKind::Copy,
                                    "全文",
                                    false,
                                    !editable_text.trim().is_empty(),
                                )
                                .clicked()
                                {
                                    action_to_finish =
                                        Some(SnipAction::CopyText(editable_text.clone()));
                                }
                                if theme::segmented_chip(ui, "段落", false, !para_txt.is_empty())
                                    .on_hover_text("智能合并自动换行为自然段落")
                                    .clicked()
                                {
                                    action_to_finish = Some(SnipAction::CopyText(para_txt));
                                }
                                if theme::segmented_chip(ui, "表格", false, !tsv_txt.is_empty())
                                    .on_hover_text("按行列聚类输出制表符 TSV，可直接粘贴进 Excel")
                                    .clicked()
                                {
                                    action_to_finish = Some(SnipAction::CopyText(tsv_txt));
                                }
                                if action_pill_button(
                                    ui,
                                    IconKind::Translate,
                                    "AI 翻译",
                                    false,
                                    !editable_text.trim().is_empty(),
                                )
                                .clicked()
                                {
                                    self.show_ocr_drawer = true;
                                    bar_translate_req = Some(editable_text.clone());
                                }
                                if theme::segmented_chip(
                                    ui,
                                    if self.inline_tr_running {
                                        "叠加中..."
                                    } else {
                                        "原位叠加"
                                    },
                                    self.inline_translate_overlay,
                                    !self.inline_tr_running && !editable_text.trim().is_empty(),
                                )
                                .on_hover_text("将 AI 译文直接覆盖绘制在截图原文上方")
                                .clicked()
                                {
                                    toggle_inline_tr = true;
                                }
                                if tool_icon_button(
                                    ui,
                                    IconKind::Drawer,
                                    self.show_ocr_drawer,
                                    true,
                                    "展开/收起可编辑结果窗口",
                                )
                                .clicked()
                                {
                                    self.show_ocr_drawer = !self.show_ocr_drawer;
                                }
                            });
                        });
                    });

                let mut translate_req: Option<String> = bar_translate_req;
                if self.show_ocr_drawer {
                    let para_for_win = format_ocr_paragraphs(&result.lines);
                    let tsv_for_win = format_ocr_table_tsv(&result.lines);
                    let summary = format!("{} 行 · {}ms", result.lines.len(), elapsed_ms);

                    egui::Area::new(egui::Id::unique((
                        "snip_ocr_result_card",
                        self.ocr_card_epoch,
                    )))
                    .movable(true)
                    .constrain_to(viewport)
                    .default_pos(Pos2::new(panel_x, panel_y))
                    .order(egui::Order::Foreground)
                    .show(ctx, |ui| {
                        theme::floating_card_frame().show(ui, |ui| {
                            ui.set_width(416.0);
                            ui.horizontal(|ui| {
                                theme::draw_drag_grip(ui);
                                ui.label(theme::fluent_glyph('\u{E8C1}', 16.5, theme::ACCENT));
                                ui.label(theme::semibold(
                                    "OCR 与 AI 翻译",
                                    14.5,
                                    theme::TEXT_PRIMARY,
                                ));
                                theme::status_pill(ui, &summary, theme::ACCENT, theme::ACCENT_SOFT);
                                ui.with_layout(
                                    egui::Layout::right_to_left(egui::Align::Center),
                                    |ui| {
                                        if tool_icon_button_toned(
                                            ui,
                                            IconKind::Close,
                                            false,
                                            true,
                                            IconButtonTone::Danger,
                                            26.0,
                                            "收起结果面板",
                                        )
                                        .clicked()
                                        {
                                            self.show_ocr_drawer = false;
                                        }
                                    },
                                );
                            });

                            ui.add_space(6.0);
                            if editable_text.trim().is_empty() {
                                egui::Frame::NONE
                                    .fill(theme::WARNING_SOFT)
                                    .corner_radius(CornerRadius::same(8))
                                    .inner_margin(egui::Margin::same(10))
                                    .show(ui, |ui| {
                                        ui.colored_label(
                                            theme::WARNING,
                                            "选区内未识别到文字，可拖动选区边缘放大后点击「重识」",
                                        );
                                    });
                            } else {
                                egui::Frame::NONE
                                    .fill(theme::SURFACE_SUBTLE)
                                    .stroke(Stroke::new(1.0, theme::BORDER_SUBTLE))
                                    .corner_radius(CornerRadius::same(8))
                                    .inner_margin(egui::Margin::same(8))
                                    .show(ui, |ui| {
                                        egui::ScrollArea::vertical()
                                            .max_height(240.0)
                                            .auto_shrink([false, true])
                                            .show(ui, |ui| {
                                                let inner_w =
                                                    (ui.available_width() - 6.0).max(200.0);
                                                ui.add(
                                                    egui::TextEdit::multiline(editable_text)
                                                        .frame(egui::Frame::NONE)
                                                        .desired_width(inner_w)
                                                        .desired_rows(9),
                                                );
                                            });
                                    });
                            }

                            ui.add_space(8.0);
                            ui.horizontal_wrapped(|ui| {
                                ui.spacing_mut().item_spacing.x = 5.0;
                                ui.spacing_mut().item_spacing.y = 5.0;
                                if action_pill_button(
                                    ui,
                                    IconKind::Copy,
                                    "复制全文",
                                    true,
                                    !editable_text.trim().is_empty(),
                                )
                                .clicked()
                                {
                                    action_to_finish =
                                        Some(SnipAction::CopyText(editable_text.clone()));
                                }
                                if theme::styled_button(
                                    ui,
                                    "复制选中",
                                    ButtonTone::Secondary,
                                    has_word_sel,
                                )
                                .clicked()
                                {
                                    action_to_finish =
                                        Some(SnipAction::CopyText(selected_word_txt));
                                }
                                if theme::styled_button(
                                    ui,
                                    "段落",
                                    ButtonTone::Secondary,
                                    !para_for_win.is_empty(),
                                )
                                .clicked()
                                {
                                    action_to_finish = Some(SnipAction::CopyText(para_for_win));
                                }
                                if theme::styled_button(
                                    ui,
                                    "表格",
                                    ButtonTone::Secondary,
                                    !tsv_for_win.is_empty(),
                                )
                                .clicked()
                                {
                                    action_to_finish = Some(SnipAction::CopyText(tsv_for_win));
                                }
                                let tr_busy =
                                    matches!(self.translate_state, TranslateState::Running(_));
                                if action_pill_button(
                                    ui,
                                    IconKind::Translate,
                                    if tr_busy { "翻译中..." } else { "AI 翻译" },
                                    false,
                                    !tr_busy && !editable_text.trim().is_empty(),
                                )
                                .clicked()
                                {
                                    translate_req = Some(editable_text.clone());
                                }
                                let inline_btn_lbl = if self.inline_tr_running {
                                    format!("叠加 {}/{}", self.inline_tr_done, self.inline_tr_total)
                                } else {
                                    "原位叠加".to_string()
                                };
                                if theme::segmented_chip(
                                    ui,
                                    &inline_btn_lbl,
                                    self.inline_translate_overlay,
                                    !self.inline_tr_running && !editable_text.trim().is_empty(),
                                )
                                .on_hover_text("将译文直接原位覆盖到选区图上并收起卡片")
                                .clicked()
                                {
                                    toggle_inline_tr = true;
                                }
                                if theme::styled_button(ui, "重识", ButtonTone::Ghost, true)
                                    .clicked()
                                {
                                    rerun_ocr = true;
                                }
                            });

                            match &self.translate_state {
                                TranslateState::Idle => {}
                                TranslateState::Running(partial) => {
                                    ui.add_space(8.0);
                                    if partial.is_empty() {
                                        egui::Frame::NONE
                                            .fill(theme::ACCENT_SOFT)
                                            .corner_radius(CornerRadius::same(8))
                                            .inner_margin(egui::Margin::same(10))
                                            .show(ui, |ui| {
                                                ui.horizontal(|ui| {
                                                    ui.spinner();
                                                    ui.label(
                                                        egui::RichText::new("正在连接 AI 翻译...")
                                                            .size(12.5)
                                                            .color(theme::ACCENT),
                                                    );
                                                });
                                            });
                                    } else {
                                        egui::Frame::NONE
                                            .fill(theme::SUCCESS_SOFT)
                                            .stroke(Stroke::new(
                                                1.0,
                                                Color32::from_rgba_unmultiplied(21, 128, 61, 45),
                                            ))
                                            .corner_radius(CornerRadius::same(8))
                                            .inner_margin(egui::Margin::same(10))
                                            .show(ui, |ui| {
                                                ui.horizontal(|ui| {
                                                    ui.spinner();
                                                    ui.label(theme::semibold(
                                                        "AI 译文生成中...",
                                                        12.0,
                                                        theme::SUCCESS,
                                                    ));
                                                });
                                                ui.add_space(4.0);
                                                egui::ScrollArea::vertical()
                                                    .id_salt("snip_translate_scroll")
                                                    .max_height(120.0)
                                                    .show(ui, |ui| {
                                                        ui.label(
                                                            egui::RichText::new(partial)
                                                                .size(12.5)
                                                                .color(theme::TEXT_PRIMARY),
                                                        );
                                                    });
                                            });
                                    }
                                }
                                TranslateState::Error(err) => {
                                    ui.add_space(8.0);
                                    egui::Frame::NONE
                                        .fill(theme::DANGER_SOFT)
                                        .corner_radius(CornerRadius::same(8))
                                        .inner_margin(egui::Margin::same(10))
                                        .show(ui, |ui| {
                                            ui.colored_label(theme::DANGER, err);
                                        });
                                }
                                TranslateState::Ready(translated) => {
                                    ui.add_space(8.0);
                                    egui::Frame::NONE
                                        .fill(theme::SUCCESS_SOFT)
                                        .stroke(Stroke::new(
                                            1.0,
                                            Color32::from_rgba_unmultiplied(21, 128, 61, 45),
                                        ))
                                        .corner_radius(CornerRadius::same(8))
                                        .inner_margin(egui::Margin::same(10))
                                        .show(ui, |ui| {
                                            ui.horizontal(|ui| {
                                                ui.label(theme::semibold(
                                                    "AI 译文",
                                                    12.0,
                                                    theme::SUCCESS,
                                                ));
                                                ui.with_layout(
                                                    egui::Layout::right_to_left(
                                                        egui::Align::Center,
                                                    ),
                                                    |ui| {
                                                        if theme::styled_button(
                                                            ui,
                                                            "复制译文",
                                                            ButtonTone::Success,
                                                            true,
                                                        )
                                                        .clicked()
                                                        {
                                                            action_to_finish =
                                                                Some(SnipAction::CopyText(
                                                                    translated.clone(),
                                                                ));
                                                        }
                                                    },
                                                );
                                            });
                                            ui.add_space(4.0);
                                            egui::ScrollArea::vertical()
                                                .id_salt("snip_translate_scroll")
                                                .max_height(120.0)
                                                .show(ui, |ui| {
                                                    ui.label(
                                                        egui::RichText::new(translated)
                                                            .size(12.5)
                                                            .color(theme::TEXT_PRIMARY),
                                                    );
                                                });
                                        });
                                }
                            }
                        });
                    });
                }
                if let Some(to_tr) = translate_req {
                    self.trigger_translate(ctx, to_tr);
                }
                if toggle_inline_tr {
                    self.trigger_inline_translate(ctx);
                }

                if let Some(action) = action_to_finish {
                    self.finish_with(ctx, action);
                } else if rerun_ocr {
                    self.trigger_ocr(ctx);
                }
            }
        }

        if cancel_running || clear_error {
            self.ocr_state = OcrState::Idle;
            self.ocr_rx = None;
            self.show_ocr_drawer = false;
        } else if retry_ocr {
            self.trigger_ocr(ctx);
        }
    }

    fn draw_pending_text_editor(&mut self, ctx: &egui::Context, sel: Rect, ppp: f32) {
        let Some(mut pending) = self.pending_text.take() else {
            return;
        };
        let pos = Pos2::new(
            (sel.x as f32 + pending.pos_local.0) / ppp,
            (sel.y as f32 + pending.pos_local.1) / ppp,
        );
        let mut commit = false;
        let mut cancel = false;

        egui::Area::new(egui::Id::unique("snip_inline_text"))
            .fixed_pos(pos)
            .order(egui::Order::Foreground)
            .show(ctx, |ui| {
                theme::floating_bar_frame().show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 4.0;
                        let resp = ui.add(
                            egui::TextEdit::singleline(&mut pending.content)
                                .desired_width(196.0)
                                .hint_text("输入标注文字，Enter 确认"),
                        );
                        if pending.request_focus {
                            resp.request_focus();
                            pending.request_focus = false;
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
            let txt = pending.content.trim().to_string();
            if !txt.is_empty() {
                if let Some(edit_idx) = pending.edit_index {
                    self.annotations.update_text(edit_idx, txt);
                } else {
                    let mut item = AnnotationItem::new(
                        self.active_color,
                        self.stroke_px,
                        AnnotationShape::Text {
                            pos: pending.pos_local,
                            content: txt,
                            font_size: pending.font_size,
                        },
                    );
                    item.shadow = self.shadow_shapes;
                    self.annotations.push(item);
                }
            }
        } else if !cancel {
            self.pending_text = Some(pending);
        }
    }

    fn select_annotation_tool(&mut self, tool: Option<AnnotationTool>) {
        self.active_tool = tool;
        if let Some(t) = tool {
            self.show_effects_popover = false;
            match tool_slot_group(t) {
                Some(ToolSlotGroup::Shape) => self.last_shape_tool = t,
                Some(ToolSlotGroup::Draw) => self.last_draw_tool = t,
                Some(ToolSlotGroup::Focus) => self.last_focus_tool = t,
                Some(ToolSlotGroup::Text) => self.last_text_tool = t,
                None => {}
            }
        }
        self.draft_annotation = None;
        self.pending_text = None;
        if self.active_tool != Some(AnnotationTool::Select) {
            self.selected_annotation = None;
            self.dragging_annotation = None;
            self.dragging_handle = None;
        }
    }

    fn draw_annotations(
        &mut self,
        ctx: &egui::Context,
        painter: &egui::Painter,
        sel: Rect,
        ppp: f32,
    ) {
        let sel_logical = rect_px_to_egui(sel, ppp);

        let draft_item = self.draft_annotation.as_ref().and_then(|d| {
            d.to_item(sel).or_else(|| {
                (d.tool == AnnotationTool::Arrow).then_some(AnnotationItem {
                    color: d.color,
                    stroke_px: d.stroke_px,
                    dashed: d.dashed,
                    shadow: d.shadow,
                    shape: AnnotationShape::Arrow {
                        start: d.start_local,
                        end: d.current_local,
                    },
                })
            })
        });

        let draft_has_pixel_fx = draft_item.as_ref().is_some_and(|it| {
            matches!(
                it.shape,
                AnnotationShape::Mosaic { .. }
                    | AnnotationShape::Blur { .. }
                    | AnnotationShape::Loupe { .. }
            )
        });

        // Real-time WYSIWYG preview for Mosaic and Blur inside the selection cutout.
        if self.annotations.has_pixel_effects() || draft_has_pixel_fx {
            let rev = self.annotations.revision();
            let cache_hit = !draft_has_pixel_fx
                && self
                    .effect_preview
                    .as_ref()
                    .is_some_and(|(r, s, _)| *r == rev && *s == sel);

            if !cache_hit {
                if let Ok(cropped) = self.screenshot.crop(sel) {
                    let mut items = self.annotations.items().to_vec();
                    if let Some(ref d) = draft_item {
                        items.push(d.clone());
                    }
                    let fx_img = render_pixel_effects_only(&cropped, &items);
                    let rgba = fx_img.to_rgba();
                    let color_img = ColorImage::from_rgba_unmultiplied(
                        [fx_img.width as usize, fx_img.height as usize],
                        &rgba,
                    );
                    let tex =
                        ctx.load_texture("snip_fx_preview", color_img, TextureOptions::LINEAR);
                    let cache_rev = if draft_has_pixel_fx { u64::MAX } else { rev };
                    self.effect_preview = Some((cache_rev, sel, tex));
                }
            }

            if let Some((_, cached_sel, tex)) = &self.effect_preview {
                if *cached_sel == sel {
                    painter.image(
                        tex.id(),
                        sel_logical,
                        EguiRect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)),
                        Color32::WHITE,
                    );
                }
            }
        } else {
            self.effect_preview = None;
        }

        let clipped = painter.with_clip_rect(sel_logical);
        for (idx, item) in self.annotations.items().iter().enumerate() {
            paint_annotation_item(
                &clipped,
                sel,
                item,
                ppp,
                self.selected_annotation == Some(idx),
                false,
            );
        }
        if let Some(item) = &draft_item {
            paint_annotation_item(&clipped, sel, item, ppp, false, true);
        }
        if self.watermark.enabled {
            let wm_preview = expand_watermark_tokens_now(self.watermark.text.trim());
            if !wm_preview.is_empty() {
                let alpha =
                    ((self.watermark.opacity as f32 / 100.0) * 255.0).clamp(28.0, 210.0) as u8;
                let wm_col = Color32::from_rgba_unmultiplied(
                    self.watermark.color.r,
                    self.watermark.color.g,
                    self.watermark.color.b,
                    alpha,
                );
                let font =
                    FontId::proportional((self.watermark.font_size as f32 / ppp).clamp(11.0, 28.0));
                match self.watermark.mode {
                    WatermarkMode::DiagonalTile => {
                        for r in 0..2 {
                            for c in 0..2 {
                                let fx = (c as f32 + 0.5) / 2.0;
                                let fy = (r as f32 + 0.5) / 2.0;
                                let pt = Pos2::new(
                                    sel_logical.left() + sel_logical.width() * fx,
                                    sel_logical.top() + sel_logical.height() * fy,
                                );
                                clipped.text(
                                    pt,
                                    Align2::CENTER_CENTER,
                                    &wm_preview,
                                    font.clone(),
                                    wm_col,
                                );
                            }
                        }
                    }
                    WatermarkMode::BottomRight => {
                        clipped.text(
                            sel_logical.right_bottom() - Vec2::new(14.0, 12.0),
                            Align2::RIGHT_BOTTOM,
                            &wm_preview,
                            font,
                            wm_col,
                        );
                    }
                    WatermarkMode::BottomLeft => {
                        clipped.text(
                            Pos2::new(sel_logical.left() + 14.0, sel_logical.bottom() - 12.0),
                            Align2::LEFT_BOTTOM,
                            &wm_preview,
                            font,
                            wm_col,
                        );
                    }
                    WatermarkMode::Center => {
                        clipped.text(
                            sel_logical.center(),
                            Align2::CENTER_CENTER,
                            &wm_preview,
                            font,
                            wm_col,
                        );
                    }
                }
            }
        }
    }

    fn draw_toolbar(&mut self, ctx: &egui::Context, ppp: f32) {
        let Some(sel) = self.selected_rect else {
            return;
        };
        let sel_logical = rect_px_to_egui(sel, ppp);
        let sel_i32 = Rect::new(
            sel_logical.left().round() as i32,
            sel_logical.top().round() as i32,
            sel_logical.width().round() as i32,
            sel_logical.height().round() as i32,
        );
        let viewport = ctx.content_rect();
        let has_history = self.annotations.can_undo() || self.annotations.can_redo();
        let est_w = estimated_snip_toolbar_width(has_history);
        let (tx, ty) = toolbar_position(sel_i32, viewport.width(), viewport.height(), est_w, 42.0);

        let mut finish_action: Option<SnipAction> = None;
        let mut start_ocr = false;
        let mut start_translate = false;
        let mut start_auto_redact = false;

        // Compact single-row grouped capsule (~526px idle / ~596px with Undo/Redo).
        egui::Area::new(egui::Id::unique("snip_toolbar"))
            .fixed_pos(Pos2::new(tx, ty))
            .order(egui::Order::Foreground)
            .show(ctx, |ui| {
                theme::floating_bar_frame().show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 2.0;

                        enum MainSlot {
                            Group {
                                group: ToolSlotGroup,
                                default_tool: AnnotationTool,
                                tip: &'static str,
                            },
                            Single {
                                tool: AnnotationTool,
                                tip: &'static str,
                            },
                        }

                        let slots = [
                            MainSlot::Group {
                                group: ToolSlotGroup::Shape,
                                default_tool: self.last_shape_tool,
                                tip: "形状与选择 (矩形 / 椭圆 / 选择移动)",
                            },
                            MainSlot::Single {
                                tool: AnnotationTool::Arrow,
                                tip: "箭头标注",
                            },
                            MainSlot::Group {
                                group: ToolSlotGroup::Draw,
                                default_tool: self.last_draw_tool,
                                tip: "画笔与荧光笔",
                            },
                            MainSlot::Group {
                                group: ToolSlotGroup::Focus,
                                default_tool: self.last_focus_tool,
                                tip: "遮盖与聚焦 (马赛克 / 模糊 / 聚光灯 / 放大镜 / 隐私打码)",
                            },
                            MainSlot::Group {
                                group: ToolSlotGroup::Text,
                                default_tool: self.last_text_tool,
                                tip: "文字与步骤序号",
                            },
                            MainSlot::Single {
                                tool: AnnotationTool::Eraser,
                                tip: "橡皮擦 (点击或拖动擦除标注)",
                            },
                        ];

                        for slot in slots {
                            match slot {
                                MainSlot::Group {
                                    group,
                                    default_tool,
                                    tip,
                                } => {
                                    let is_active =
                                        self.active_tool.and_then(tool_slot_group) == Some(group);
                                    let resp = tool_icon_button_toned(
                                        ui,
                                        tool_to_icon(default_tool),
                                        is_active,
                                        true,
                                        IconButtonTone::Default,
                                        30.0,
                                        tip,
                                    );
                                    paint_group_caret(ui.painter(), resp.rect, is_active);
                                    if resp.clicked() {
                                        if is_active {
                                            self.select_annotation_tool(None);
                                        } else {
                                            self.select_annotation_tool(Some(default_tool));
                                        }
                                    }
                                }
                                MainSlot::Single { tool, tip } => {
                                    let is_active = self.active_tool == Some(tool);
                                    let tone = if tool == AnnotationTool::Eraser && is_active {
                                        IconButtonTone::Danger
                                    } else {
                                        IconButtonTone::Default
                                    };
                                    if tool_icon_button_toned(
                                        ui,
                                        tool_to_icon(tool),
                                        is_active,
                                        true,
                                        tone,
                                        30.0,
                                        tip,
                                    )
                                    .clicked()
                                    {
                                        self.select_annotation_tool(if is_active {
                                            None
                                        } else {
                                            Some(tool)
                                        });
                                    }
                                }
                            }
                        }

                        if has_history {
                            theme::vertical_divider(ui, 20.0);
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
                        }

                        theme::vertical_divider(ui, 20.0);
                        if tool_icon_button(ui, IconKind::Scroll, false, true, "长截图 (L)")
                            .clicked()
                        {
                            let screen_rect = self.sel_screen_rect(sel);
                            finish_action = Some(SnipAction::StartScroll { screen_rect });
                        }
                        if tool_icon_button(ui, IconKind::Record, false, true, "录屏 GIF / MP4 (G)")
                            .clicked()
                        {
                            let screen_rect = self.sel_screen_rect(sel);
                            finish_action = Some(SnipAction::StartRecord { screen_rect });
                        }
                        if tool_icon_button(
                            ui,
                            IconKind::Ocr,
                            !matches!(self.ocr_state, OcrState::Idle),
                            self.ocr_engine.is_some(),
                            "识别文字 OCR (T)",
                        )
                        .clicked()
                        {
                            start_ocr = true;
                        }
                        if tool_icon_button(
                            ui,
                            IconKind::Translate,
                            self.show_ocr_drawer
                                && !matches!(self.translate_state, TranslateState::Idle),
                            self.ocr_engine.is_some(),
                            "OCR 并 AI 翻译 (Y)",
                        )
                        .clicked()
                        {
                            start_translate = true;
                        }

                        theme::vertical_divider(ui, 20.0);
                        let fx_active = self.beautify.enabled
                            || self.rounded_crop
                            || self.watermark.enabled
                            || self.show_effects_popover;
                        let fx_resp = tool_icon_button(
                            ui,
                            IconKind::Beautify,
                            fx_active,
                            true,
                            "外观效果 (美化套壳 / 圆角 / 自定义水印 / 隐私打码)",
                        );
                        paint_group_caret(ui.painter(), fx_resp.rect, fx_active);
                        if fx_resp.clicked() {
                            self.show_effects_popover = !self.show_effects_popover;
                            if self.show_effects_popover {
                                self.select_annotation_tool(None);
                            }
                        }
                        if tool_icon_button(ui, IconKind::Pin, false, true, "贴图到桌面 (P)")
                            .clicked()
                        {
                            match self.build_pin_action(sel) {
                                Ok(act) => finish_action = Some(act),
                                Err(msg) => self.status_note = Some(msg),
                            }
                        }
                        if tool_icon_button(ui, IconKind::Save, false, true, "另存为 (Ctrl+S)")
                            .clicked()
                        {
                            match self.cropped_annotated_image(sel) {
                                Ok(image) => {
                                    finish_action = Some(SnipAction::SaveImage {
                                        image,
                                        screen_rect: self.sel_screen_rect(sel),
                                    });
                                }
                                Err(e) => self.status_note = Some(e),
                            }
                        }
                        if tool_icon_button_toned(
                            ui,
                            IconKind::Close,
                            false,
                            true,
                            IconButtonTone::Danger,
                            28.0,
                            "退出截图 (Esc)",
                        )
                        .clicked()
                        {
                            finish_action = Some(SnipAction::Cancelled);
                        }
                        if action_pill_button_toned(
                            ui,
                            IconKind::Check,
                            "复制",
                            IconButtonTone::Success,
                            true,
                        )
                        .on_hover_text("完成并复制图片 (Enter / 双击)")
                        .clicked()
                        {
                            match self.cropped_annotated_image(sel) {
                                Ok(image) => {
                                    finish_action = Some(SnipAction::CopyImage {
                                        image,
                                        screen_rect: self.sel_screen_rect(sel),
                                    });
                                }
                                Err(e) => self.status_note = Some(e),
                            }
                        }
                    });
                });
            });

        // Unified Effects popover (Beautify studio + Custom watermark + quick Privacy redact).
        if self.show_effects_popover && self.active_tool.is_none() {
            let pop_h = if self.effects_tab == EffectsPopoverTab::Beautify {
                168.0
            } else {
                174.0
            };
            let sub_y = if ty + 46.0 + pop_h <= viewport.bottom() - 8.0 {
                ty + 46.0
            } else {
                (ty - pop_h - 6.0).max(8.0)
            };
            let sub_x =
                (tx + (est_w - 390.0).max(0.0)).clamp(8.0, (viewport.right() - 404.0).max(8.0));
            egui::Area::new(egui::Id::unique("snip_effects_popover"))
                .fixed_pos(Pos2::new(sub_x, sub_y))
                .order(egui::Order::Foreground)
                .show(ctx, |ui| {
                    theme::floating_sub_bar_frame().show(ui, |ui| {
                        ui.set_min_width(376.0);
                        ui.horizontal(|ui| {
                            let beautify_lbl = if self.beautify.enabled || self.rounded_crop {
                                "美化套壳 · 已开"
                            } else {
                                "美化套壳"
                            };
                            if theme::segmented_chip(
                                ui,
                                beautify_lbl,
                                self.effects_tab == EffectsPopoverTab::Beautify,
                                true,
                            )
                            .clicked()
                            {
                                self.effects_tab = EffectsPopoverTab::Beautify;
                            }
                            let wm_lbl = if self.watermark.enabled {
                                "自定义水印 · 已开"
                            } else {
                                "自定义水印"
                            };
                            if theme::segmented_chip(
                                ui,
                                wm_lbl,
                                self.effects_tab == EffectsPopoverTab::Watermark,
                                true,
                            )
                            .clicked()
                            {
                                self.effects_tab = EffectsPopoverTab::Watermark;
                            }
                            ui.with_layout(
                                egui::Layout::right_to_left(egui::Align::Center),
                                |ui| {
                                    if theme::segmented_chip(
                                        ui,
                                        "隐私打码",
                                        self.pending_auto_redact,
                                        self.ocr_engine.is_some(),
                                    )
                                    .on_hover_text("自动识别并打码密钥/手机号/邮箱/身份证")
                                    .clicked()
                                    {
                                        start_auto_redact = true;
                                    }
                                },
                            );
                        });
                        theme::hairline_divider(ui);

                        match self.effects_tab {
                            EffectsPopoverTab::Beautify => {
                                ui.horizontal(|ui| {
                                    if theme::segmented_chip(
                                        ui,
                                        "开启套壳",
                                        self.beautify.enabled,
                                        true,
                                    )
                                    .clicked()
                                    {
                                        self.beautify.enabled = !self.beautify.enabled;
                                    }
                                    if theme::segmented_chip(
                                        ui,
                                        "仅 12px 圆角",
                                        !self.beautify.enabled && self.rounded_crop,
                                        true,
                                    )
                                    .clicked()
                                    {
                                        self.beautify.enabled = false;
                                        self.rounded_crop = !self.rounded_crop;
                                    }
                                });
                                ui.add_space(6.0);
                                ui.horizontal(|ui| {
                                    ui.label(
                                        egui::RichText::new("渐变背景")
                                            .size(11.5)
                                            .color(theme::TEXT_SECONDARY),
                                    );
                                    for preset in BeautifyPreset::ALL {
                                        let rgb = preset.preview_rgb();
                                        let col = Color32::from_rgb(rgb[0], rgb[1], rgb[2]);
                                        let selected = self.beautify.preset == preset;
                                        let (r, resp) = ui
                                            .allocate_exact_size(Vec2::splat(20.0), Sense::click());
                                        ui.painter().circle_filled(r.center(), 7.5, col);
                                        ui.painter().circle_stroke(
                                            r.center(),
                                            7.5,
                                            Stroke::new(1.0, theme::BORDER_STRONG),
                                        );
                                        if selected {
                                            ui.painter().circle_stroke(
                                                r.center(),
                                                9.5,
                                                Stroke::new(1.6, theme::ACCENT),
                                            );
                                        }
                                        if resp.on_hover_text(preset.label()).clicked() {
                                            self.beautify.preset = preset;
                                            self.beautify.enabled = true;
                                        }
                                    }
                                });
                                ui.add_space(4.0);
                                ui.horizontal(|ui| {
                                    ui.label(
                                        egui::RichText::new("窗口框")
                                            .size(11.5)
                                            .color(theme::TEXT_SECONDARY),
                                    );
                                    for style in [
                                        WindowFrameStyle::MacOS,
                                        WindowFrameStyle::Win11,
                                        WindowFrameStyle::None,
                                    ] {
                                        if theme::segmented_chip(
                                            ui,
                                            style.label(),
                                            self.beautify.frame_style == style,
                                            true,
                                        )
                                        .clicked()
                                        {
                                            self.beautify.frame_style = style;
                                            self.beautify.enabled = true;
                                        }
                                    }
                                });
                                ui.add_space(4.0);
                                ui.horizontal(|ui| {
                                    ui.label(
                                        egui::RichText::new("留白")
                                            .size(11.5)
                                            .color(theme::TEXT_SECONDARY),
                                    );
                                    for (lbl, pad) in
                                        [("紧凑 24", 24u32), ("标准 44", 44), ("宽阔 68", 68)]
                                    {
                                        if theme::segmented_chip(
                                            ui,
                                            lbl,
                                            self.beautify.padding == pad,
                                            true,
                                        )
                                        .clicked()
                                        {
                                            self.beautify.padding = pad;
                                            self.beautify.enabled = true;
                                        }
                                    }
                                });
                            }
                            EffectsPopoverTab::Watermark => {
                                ui.horizontal(|ui| {
                                    if theme::segmented_chip(
                                        ui,
                                        "开启水印",
                                        self.watermark.enabled,
                                        true,
                                    )
                                    .clicked()
                                    {
                                        self.watermark.enabled = !self.watermark.enabled;
                                    }
                                    if theme::segmented_chip(ui, "+日期", false, true)
                                        .on_hover_text("插入 {date}")
                                        .clicked()
                                    {
                                        if !self.watermark.text.contains("{date}") {
                                            self.watermark.text.push_str(" {date}");
                                        }
                                        self.watermark.enabled = true;
                                    }
                                    if theme::segmented_chip(ui, "+时间", false, true)
                                        .on_hover_text("插入 {time}")
                                        .clicked()
                                    {
                                        if !self.watermark.text.contains("{time}") {
                                            self.watermark.text.push_str(" {time}");
                                        }
                                        self.watermark.enabled = true;
                                    }
                                });
                                ui.add_space(6.0);
                                ui.horizontal(|ui| {
                                    ui.label(
                                        egui::RichText::new("文案")
                                            .size(11.5)
                                            .color(theme::TEXT_SECONDARY),
                                    );
                                    let resp = ui.add(
                                        egui::TextEdit::singleline(&mut self.watermark.text)
                                            .desired_width(296.0)
                                            .hint_text("FlashPin · {date}"),
                                    );
                                    if resp.changed() {
                                        self.watermark.enabled = true;
                                    }
                                });
                                ui.add_space(4.0);
                                ui.horizontal(|ui| {
                                    ui.label(
                                        egui::RichText::new("位置")
                                            .size(11.5)
                                            .color(theme::TEXT_SECONDARY),
                                    );
                                    for mode in WatermarkMode::ALL {
                                        if theme::segmented_chip(
                                            ui,
                                            mode.label(),
                                            self.watermark.mode == mode,
                                            true,
                                        )
                                        .clicked()
                                        {
                                            self.watermark.mode = mode;
                                            self.watermark.enabled = true;
                                        }
                                    }
                                });
                                ui.add_space(4.0);
                                ui.horizontal(|ui| {
                                    ui.label(
                                        egui::RichText::new("浓淡")
                                            .size(11.5)
                                            .color(theme::TEXT_SECONDARY),
                                    );
                                    for (op, lbl) in [(18u8, "18%"), (32u8, "32%"), (55u8, "55%")] {
                                        if theme::segmented_chip(
                                            ui,
                                            lbl,
                                            self.watermark.opacity.abs_diff(op) <= 4,
                                            true,
                                        )
                                        .clicked()
                                        {
                                            self.watermark.opacity = op;
                                            self.watermark.enabled = true;
                                        }
                                    }
                                    theme::vertical_divider(ui, 16.0);
                                    for (col, tip) in [
                                        (RgbaColor::new(15, 23, 42, 255), "深灰水印"),
                                        (RgbaColor::new(255, 255, 255, 255), "纯白水印"),
                                        (RgbaColor::new(37, 99, 235, 255), "科技蓝水印"),
                                    ] {
                                        let selected = self.watermark.color == col;
                                        let (r, resp) = ui
                                            .allocate_exact_size(Vec2::splat(18.0), Sense::click());
                                        ui.painter().circle_filled(
                                            r.center(),
                                            6.0,
                                            Color32::from_rgb(col.r, col.g, col.b),
                                        );
                                        ui.painter().circle_stroke(
                                            r.center(),
                                            6.0,
                                            Stroke::new(1.0, theme::BORDER_STRONG),
                                        );
                                        if selected {
                                            ui.painter().circle_stroke(
                                                r.center(),
                                                8.2,
                                                Stroke::new(1.5, theme::ACCENT),
                                            );
                                        }
                                        if resp.on_hover_text(tip).clicked() {
                                            self.watermark.color = col;
                                            self.watermark.enabled = true;
                                        }
                                    }
                                });
                            }
                        }
                    });
                });
        }

        // Secondary contextual sub-toolbar: sub-tool switcher + applicable tool options.
        if let Some(active_tool) = self.active_tool.filter(|t| *t != AnnotationTool::Eraser) {
            let sub_y = if ty + 46.0 + 42.0 <= viewport.bottom() - 8.0 {
                ty + 46.0
            } else {
                (ty - 44.0).max(8.0)
            };
            let sub_x = tx.clamp(8.0, (viewport.right() - 560.0).max(8.0));
            egui::Area::new(egui::Id::unique("snip_prop_bar"))
                .fixed_pos(Pos2::new(sub_x, sub_y))
                .order(egui::Order::Foreground)
                .show(ctx, |ui| {
                    theme::floating_sub_bar_frame().show(ui, |ui| {
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = 4.0;
                            let mut has_left_section = false;

                            if let Some(group) = tool_slot_group(active_tool) {
                                has_left_section = true;
                                let members: &[(&str, AnnotationTool)] = match group {
                                    ToolSlotGroup::Shape => &[
                                        ("矩形", AnnotationTool::Rectangle),
                                        ("椭圆", AnnotationTool::Ellipse),
                                        ("选择", AnnotationTool::Select),
                                    ],
                                    ToolSlotGroup::Draw => &[
                                        ("画笔", AnnotationTool::Freehand),
                                        ("荧光笔", AnnotationTool::Highlighter),
                                    ],
                                    ToolSlotGroup::Focus => &[
                                        ("马赛克", AnnotationTool::Mosaic),
                                        ("模糊", AnnotationTool::Blur),
                                        ("聚光灯", AnnotationTool::Spotlight),
                                        ("放大镜", AnnotationTool::Loupe),
                                    ],
                                    ToolSlotGroup::Text => &[
                                        ("文字", AnnotationTool::Text),
                                        ("序号", AnnotationTool::StepNumber),
                                    ],
                                };
                                for &(lbl, sub_tool) in members {
                                    if theme::segmented_chip(ui, lbl, active_tool == sub_tool, true)
                                        .on_hover_text(sub_tool.label())
                                        .clicked()
                                    {
                                        self.select_annotation_tool(Some(sub_tool));
                                    }
                                }
                                if group == ToolSlotGroup::Focus
                                    && theme::segmented_chip(
                                        ui,
                                        "隐私打码",
                                        self.pending_auto_redact,
                                        self.ocr_engine.is_some(),
                                    )
                                    .on_hover_text("自动识别并遮盖密钥/手机号/邮箱/身份证")
                                    .clicked()
                                {
                                    start_auto_redact = true;
                                }
                            }

                            let show_stroke_dots = matches!(
                                active_tool,
                                AnnotationTool::Rectangle
                                    | AnnotationTool::Ellipse
                                    | AnnotationTool::Arrow
                                    | AnnotationTool::Freehand
                                    | AnnotationTool::Highlighter
                                    | AnnotationTool::Loupe
                            );
                            let show_color_swatches = matches!(
                                active_tool,
                                AnnotationTool::Rectangle
                                    | AnnotationTool::Ellipse
                                    | AnnotationTool::Arrow
                                    | AnnotationTool::Freehand
                                    | AnnotationTool::Highlighter
                                    | AnnotationTool::Loupe
                                    | AnnotationTool::Text
                                    | AnnotationTool::StepNumber
                            );

                            if show_stroke_dots {
                                if has_left_section {
                                    theme::vertical_divider(ui, 18.0);
                                }
                                has_left_section = true;
                                for (radius, width_val, tip) in [
                                    (2.2_f32, 2.5_f32, "细线宽 / 小半径"),
                                    (3.6, 4.5, "中线宽 / 中半径"),
                                    (5.2, 7.5, "粗线宽 / 大半径"),
                                ] {
                                    let selected = (self.stroke_px - width_val).abs() < 0.2;
                                    let (rect, resp) =
                                        ui.allocate_exact_size(Vec2::splat(20.0), Sense::click());
                                    if selected {
                                        ui.painter().circle_stroke(
                                            rect.center(),
                                            8.5,
                                            Stroke::new(1.5, theme::ACCENT),
                                        );
                                    }
                                    ui.painter().circle_filled(
                                        rect.center(),
                                        radius,
                                        if selected {
                                            theme::ACCENT
                                        } else {
                                            theme::TEXT_SECONDARY
                                        },
                                    );
                                    if resp.on_hover_text(tip).clicked() {
                                        self.stroke_px = width_val;
                                    }
                                }
                            }

                            if show_color_swatches {
                                if has_left_section {
                                    theme::vertical_divider(ui, 18.0);
                                }
                                has_left_section = true;
                                for swatch in RgbaColor::PALETTE {
                                    let col = Color32::from_rgba_unmultiplied(
                                        swatch.r, swatch.g, swatch.b, swatch.a,
                                    );
                                    let selected = self.active_color == swatch;
                                    let (rect, resp) =
                                        ui.allocate_exact_size(Vec2::splat(18.0), Sense::click());
                                    ui.painter().circle_filled(rect.center(), 6.0, col);
                                    ui.painter().circle_stroke(
                                        rect.center(),
                                        6.0,
                                        Stroke::new(1.0, theme::BORDER_STRONG),
                                    );
                                    if selected {
                                        ui.painter().circle_stroke(
                                            rect.center(),
                                            8.2,
                                            Stroke::new(1.6, theme::ACCENT),
                                        );
                                    }
                                    if resp.clicked() {
                                        self.active_color = swatch;
                                        if let Some(idx) = self.selected_annotation {
                                            self.annotations.set_color(idx, swatch);
                                        }
                                    }
                                }
                            }

                            let has_shape_opts = matches!(
                                active_tool,
                                AnnotationTool::Rectangle
                                    | AnnotationTool::Ellipse
                                    | AnnotationTool::Arrow
                                    | AnnotationTool::Freehand
                                    | AnnotationTool::Text
                                    | AnnotationTool::StepNumber
                                    | AnnotationTool::Loupe
                            );
                            if has_shape_opts && has_left_section {
                                theme::vertical_divider(ui, 18.0);
                            }

                            if matches!(
                                active_tool,
                                AnnotationTool::Rectangle | AnnotationTool::Ellipse
                            ) {
                                let lbl = if self.filled_shapes {
                                    "实心"
                                } else {
                                    "空心"
                                };
                                if theme::segmented_chip(ui, lbl, self.filled_shapes, true)
                                    .on_hover_text("切换空心边框或实心填充")
                                    .clicked()
                                {
                                    self.filled_shapes = !self.filled_shapes;
                                }
                            }
                            if matches!(
                                active_tool,
                                AnnotationTool::Rectangle
                                    | AnnotationTool::Ellipse
                                    | AnnotationTool::Arrow
                                    | AnnotationTool::Freehand
                            ) && theme::segmented_chip(ui, "虚线", self.dashed_shapes, true)
                                .on_hover_text("切换实线/虚线边框")
                                .clicked()
                            {
                                self.dashed_shapes = !self.dashed_shapes;
                            }
                            if matches!(
                                active_tool,
                                AnnotationTool::Rectangle
                                    | AnnotationTool::Ellipse
                                    | AnnotationTool::Arrow
                                    | AnnotationTool::Freehand
                                    | AnnotationTool::Text
                                    | AnnotationTool::StepNumber
                            ) && theme::segmented_chip(ui, "阴影", self.shadow_shapes, true)
                                .on_hover_text("开关标注投影")
                                .clicked()
                            {
                                self.shadow_shapes = !self.shadow_shapes;
                            }
                            if active_tool == AnnotationTool::Loupe {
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
                            if active_tool == AnnotationTool::Text {
                                for sz in [14.0_f32, 20.0, 28.0, 36.0] {
                                    let active = (self.text_font_size - sz).abs() < 0.5;
                                    if theme::segmented_chip(
                                        ui,
                                        &format!("{}", sz as u32),
                                        active,
                                        true,
                                    )
                                    .on_hover_text("文字字号")
                                    .clicked()
                                    {
                                        self.text_font_size = sz;
                                        if let Some(idx) = self.selected_annotation {
                                            self.annotations.update_text_font_size(idx, sz);
                                        }
                                    }
                                }
                            }
                            if active_tool == AnnotationTool::StepNumber {
                                let cur_step = self.annotations.peek_next_step_number();
                                if theme::segmented_chip(ui, "-", false, cur_step > 1)
                                    .on_hover_text("减小下一个序号")
                                    .clicked()
                                {
                                    self.annotations
                                        .set_next_step_number(cur_step.saturating_sub(1).max(1));
                                }
                                ui.label(theme::semibold(
                                    format!("#{cur_step}"),
                                    12.0,
                                    theme::ACCENT,
                                ));
                                if theme::segmented_chip(ui, "+", false, true)
                                    .on_hover_text("增大下一个序号")
                                    .clicked()
                                {
                                    self.annotations
                                        .set_next_step_number(cur_step.saturating_add(1));
                                }
                            }
                        });
                    });
                });
        }

        if let Some(note) = self.status_note.clone() {
            let note_color = if note.contains("失败") || note.contains("错误") {
                theme::DANGER
            } else {
                theme::TEXT_PRIMARY
            };
            egui::Area::new(egui::Id::unique("snip_status_note"))
                .fixed_pos(Pos2::new(tx, (ty - 32.0).max(8.0)))
                .order(egui::Order::Foreground)
                .show(ctx, |ui| {
                    theme::floating_sub_bar_frame().show(ui, |ui| {
                        ui.colored_label(note_color, note);
                    });
                });
        }

        if !self.qr_results.is_empty() {
            let qr_text = self.qr_results[0].clone();
            let preview: String = qr_text.chars().take(28).collect();
            let qr_lbl = if qr_text.chars().count() > 28 {
                format!("二维码: {preview}… · 复制")
            } else {
                format!("二维码: {preview} · 复制")
            };
            let qr_pos = Pos2::new(
                sel_logical
                    .left()
                    .clamp(8.0, (viewport.right() - 260.0).max(8.0)),
                (sel_logical.top() - 34.0).max(8.0),
            );
            egui::Area::new(egui::Id::unique("snip_qr_banner"))
                .fixed_pos(qr_pos)
                .order(egui::Order::Foreground)
                .show(ctx, |ui| {
                    if action_pill_button(ui, IconKind::Qr, &qr_lbl, true, true).clicked() {
                        finish_action = Some(SnipAction::CopyText(qr_text.clone()));
                    }
                });
        }

        if let Some(action) = finish_action {
            self.finish_with(ctx, action);
        } else if start_auto_redact {
            self.trigger_auto_redact(ctx);
        } else if start_translate {
            self.trigger_ocr_and_translate(ctx);
        } else if start_ocr {
            self.trigger_ocr(ctx);
        }
    }
}

impl eframe::App for SnipOverlayApp {
    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        if self.host_mode {
            let _ = self.poll_host_signal(ctx);
            if self.dormant && self.hosted_pins.is_empty() {
                let idle_since = self.dormant_idle_since.get_or_insert_with(Instant::now);
                if idle_since.elapsed() >= HOST_IDLE_EXIT_TTL {
                    ctx.send_viewport_cmd(ViewportCommand::Close);
                    return;
                }
                ctx.request_repaint_after(Duration::from_millis(1000));
            } else {
                self.dormant_idle_since = None;
            }
        }
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();

        if self.host_mode {
            self.render_hosted_pins(&ctx);
        }

        if self.host_mode && self.dormant && !self.poll_host_signal(&ctx) {
            self.dormant_frames_rendered = self.dormant_frames_rendered.saturating_add(1);
            if self.dormant_frames_rendered >= 2 {
                self.hide_host_dormant(&ctx);
                if self.hosted_pins.is_empty() {
                    let idle_since = self.dormant_idle_since.get_or_insert_with(Instant::now);
                    if idle_since.elapsed() >= HOST_IDLE_EXIT_TTL {
                        ctx.send_viewport_cmd(ViewportCommand::Close);
                        return;
                    }
                    ctx.request_repaint_after(Duration::from_millis(1000));
                }
            } else {
                ctx.request_repaint_after(Duration::from_millis(16));
            }
            return;
        }

        if let Some((ref painted, started)) = self.pin_handoff {
            let done = painted.load(Ordering::Acquire) >= 2
                || started.elapsed() >= Duration::from_millis(350);
            if done {
                self.pin_handoff = None;
                self.finish_host_to_dormant(&ctx);
                return;
            }
            // Keep clean un-dimmed frozen desktop underneath the incoming topmost pin viewport
            // until it paints Frame 2, completely eliminating any disappear/reappear flash.
            let tex = self.ensure_texture(&ctx);
            ui.painter().image(
                tex.id(),
                ui.max_rect(),
                EguiRect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)),
                Color32::WHITE,
            );
            ctx.request_repaint();
            return;
        }

        self.poll_ocr_result(&ctx);
        self.poll_qr_result();
        self.poll_translate_result();

        if !self.applied_bounds {
            self.applied_bounds = true;
            if let Some(hwnd) = self.hwnd {
                unsafe {
                    let _ = SetWindowPos(
                        hwnd,
                        Some(HWND_TOPMOST),
                        self.desktop_rect.x,
                        self.desktop_rect.y,
                        self.desktop_rect.width,
                        self.desktop_rect.height,
                        SWP_SHOWWINDOW,
                    );
                    if self.host_mode {
                        let _ = ShowWindow(hwnd, SW_SHOW);
                    }
                }
            }
        }

        if self.wake_reveal_frames == 0 {
            self.wake_reveal_frames = 1;
            ctx.request_repaint();
        } else if self.wake_reveal_frames == 1 {
            self.wake_reveal_frames = 2;
            if let Some(hwnd) = self.hwnd {
                unsafe {
                    let mut wr = RECT::default();
                    if GetWindowRect(hwnd, &mut wr).is_err()
                        || wr.left != self.desktop_rect.x
                        || wr.top != self.desktop_rect.y
                        || (wr.right - wr.left) != self.desktop_rect.width
                        || (wr.bottom - wr.top) != self.desktop_rect.height
                    {
                        let _ = SetWindowPos(
                            hwnd,
                            Some(HWND_TOPMOST),
                            self.desktop_rect.x,
                            self.desktop_rect.y,
                            self.desktop_rect.width,
                            self.desktop_rect.height,
                            SWP_SHOWWINDOW,
                        );
                    }
                }
                theme::set_window_cloaked(hwnd, false);
                unsafe {
                    let _ = SetForegroundWindow(hwnd);
                }
            }
        }

        let tex = self.ensure_texture(&ctx);
        let viewport_rect = ui.max_rect();
        let (bounds_w, bounds_h) = self.bounds_px();
        let eff_ppp_x = (bounds_w / viewport_rect.width().max(1.0)).max(0.25);
        let eff_ppp_y = (bounds_h / viewport_rect.height().max(1.0)).max(0.25);
        let ppp = eff_ppp_x;

        let ptr_logical = ctx.input(|i| i.pointer.hover_pos());
        let ptr_px = ptr_logical.map(|p| {
            (
                (p.x - viewport_rect.left()) * eff_ppp_x,
                (p.y - viewport_rect.top()) * eff_ppp_y,
            )
        });

        self.handle_shortcuts(&ctx, ptr_px);

        // Background canvas handles full-screen hover / drag / click without fighting floating UI.
        let bg_resp = ui.interact(
            viewport_rect,
            ui.scope_id().with("snip_bg"),
            Sense::click_and_drag(),
        );
        let painter = ui.painter();
        painter.image(
            tex.id(),
            viewport_rect,
            EguiRect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)),
            Color32::WHITE,
        );

        let scroll_y = ctx.input(|i| i.smooth_scroll_delta.y);
        let mut eraser_hover_idx: Option<usize> = None;
        let mut eraser_reticle_pos: Option<Pos2> = None;

        match self.mode {
            SelectionMode::Hovering => {
                let mut cursor_pt = POINT::default();
                let phys_screen_pt = unsafe { GetCursorPos(&mut cursor_pt).is_ok() }
                    .then_some(Point::new(cursor_pt.x, cursor_pt.y))
                    .filter(|pt| {
                        pt.x >= self.desktop_rect.x
                            && pt.x < self.desktop_rect.right()
                            && pt.y >= self.desktop_rect.y
                            && pt.y < self.desktop_rect.bottom()
                    });
                let hover_screen_pt = phys_screen_pt
                    .or_else(|| ptr_px.map(|(px, py)| self.image_px_to_screen_point((px, py))));

                if let Some(screen_pt) = hover_screen_pt {
                    if self.last_hover_px != Some((screen_pt.x, screen_pt.y)) {
                        self.last_hover_px = Some((screen_pt.x, screen_pt.y));
                        self.visual_parent_rect = None;
                        if let Some(hit) = self.detector.detect_at(screen_pt) {
                            let origin = Point::new(self.desktop_rect.x, self.desktop_rect.y);
                            if hit.rect.width >= 300 && hit.rect.height >= 200 {
                                if let Some(vis) = detect_visual_box_at(
                                    &self.screenshot,
                                    origin,
                                    screen_pt,
                                    hit.rect,
                                ) {
                                    self.visual_parent_rect = Some(hit.rect);
                                    self.hovered_region = self.screen_rect_to_image_local(vis);
                                    self.hovered_label =
                                        format!("{} · 视觉框", format_hover_label(&hit));
                                } else {
                                    self.hovered_region = self.screen_rect_to_image_local(hit.rect);
                                    self.hovered_label = format_hover_label(&hit);
                                }
                            } else {
                                self.hovered_region = self.screen_rect_to_image_local(hit.rect);
                                self.hovered_label = format_hover_label(&hit);
                            }
                        } else {
                            self.hovered_region = None;
                            self.hovered_label.clear();
                        }
                    }

                    if let Some(refined) = self.detector.poll_refinement(screen_pt) {
                        let origin = Point::new(self.desktop_rect.x, self.desktop_rect.y);
                        if refined.rect.width >= 300 && refined.rect.height >= 200 {
                            if let Some(vis) = detect_visual_box_at(
                                &self.screenshot,
                                origin,
                                screen_pt,
                                refined.rect,
                            ) {
                                self.visual_parent_rect = Some(refined.rect);
                                self.hovered_region = self.screen_rect_to_image_local(vis);
                                self.hovered_label =
                                    format!("{} · 视觉框", format_hover_label(&refined));
                            } else {
                                self.visual_parent_rect = None;
                                self.hovered_region = self.screen_rect_to_image_local(refined.rect);
                                self.hovered_label = format_hover_label(&refined);
                            }
                        } else {
                            self.visual_parent_rect = None;
                            self.hovered_region = self.screen_rect_to_image_local(refined.rect);
                            self.hovered_label = format_hover_label(&refined);
                        }
                    } else if self.detector.has_pending_refinement() {
                        ctx.request_repaint_after(Duration::from_millis(16));
                    }

                    if scroll_y.abs() > 0.1 && bg_resp.hovered() {
                        let stepped = if scroll_y > 0.0 {
                            if let Some(parent) = self.visual_parent_rect.take() {
                                self.hovered_label = self
                                    .hovered_label
                                    .strip_suffix(" · 视觉框")
                                    .unwrap_or(&self.hovered_label)
                                    .to_string();
                                Some(parent)
                            } else {
                                self.detector.step_parent()
                            }
                        } else {
                            self.visual_parent_rect = None;
                            self.detector.step_child(screen_pt)
                        };
                        if let Some(r) = stepped {
                            self.hovered_region = self.screen_rect_to_image_local(r);
                        }
                    }
                }

                if !self.armed_for_input {
                    let down = ctx.input(|i| i.pointer.primary_down());
                    if !down && self.opened_at.elapsed() >= Duration::from_millis(90) {
                        self.armed_for_input = true;
                    }
                    self.press_origin_px = None;
                } else if bg_resp.secondary_clicked() {
                    self.press_origin_px = None;
                    self.finish_with(&ctx, SnipAction::Cancelled);
                    return;
                } else if !ctx.is_pointer_over_egui() {
                    let (pressed, down) =
                        ctx.input(|i| (i.pointer.primary_pressed(), i.pointer.primary_down()));
                    if pressed {
                        self.press_origin_px = ptr_px;
                    }
                    if let Some(origin) = self.press_origin_px {
                        if down {
                            if let Some(cur) = ptr_px {
                                let dx = cur.0 - origin.0;
                                let dy = cur.1 - origin.1;
                                if dx * dx + dy * dy >= 9.0 {
                                    self.press_origin_px = None;
                                    self.mode = SelectionMode::Dragging {
                                        start_px: origin,
                                        current_px: cur,
                                    };
                                    self.selected_rect =
                                        normalize_drag_rect(origin, cur, bounds_w, bounds_h);
                                }
                            }
                        } else {
                            // Genuine click without drag: lock onto hovered window if any.
                            self.press_origin_px = None;
                            if let Some(hovered) = self.hovered_region {
                                self.selected_rect = Some(hovered);
                                self.enter_selected_mode(&ctx);
                            }
                        }
                    }
                } else {
                    self.press_origin_px = None;
                }

                ctx.set_cursor_icon(CursorIcon::Crosshair);
            }
            SelectionMode::Dragging { start_px, .. } => {
                let current_px = ptr_px.unwrap_or(start_px);
                self.mode = SelectionMode::Dragging {
                    start_px,
                    current_px,
                };
                self.selected_rect = normalize_drag_rect(start_px, current_px, bounds_w, bounds_h);

                if bg_resp.drag_stopped() {
                    if self.selected_rect.is_some() {
                        self.enter_selected_mode(&ctx);
                    } else {
                        self.mode = SelectionMode::Hovering;
                    }
                }
                ctx.set_cursor_icon(CursorIcon::Crosshair);
            }
            SelectionMode::Selected => {
                if bg_resp.secondary_clicked() && !ctx.is_pointer_over_egui() {
                    let hit_selected_ann = if self.active_tool == Some(AnnotationTool::Select) {
                        if let (Some(sel), Some(px_pt), Some(ptr_l)) =
                            (self.selected_rect, ptr_px, ptr_logical)
                        {
                            let local_pt = (
                                (px_pt.0 - sel.x as f32).clamp(0.0, sel.width as f32),
                                (px_pt.1 - sel.y as f32).clamp(0.0, sel.height as f32),
                            );
                            self.annotations
                                .hit_test(local_pt, 6.0 * ppp)
                                .map(|idx| (idx, ptr_l))
                        } else {
                            None
                        }
                    } else {
                        None
                    };
                    if let Some((idx, pos)) = hit_selected_ann {
                        self.selected_annotation = Some(idx);
                        self.ann_context = Some((idx, pos));
                    } else if self.ann_context.take().is_some() {
                    } else if self.active_tool.is_some()
                        || self.draft_annotation.is_some()
                        || self.selected_annotation.is_some()
                    {
                        self.active_tool = None;
                        self.draft_annotation = None;
                        self.selected_annotation = None;
                        self.dragging_annotation = None;
                        self.dragging_handle = None;
                    } else {
                        self.selected_rect = None;
                        self.clear_selection_extras();
                        self.mode = SelectionMode::Hovering;
                    }
                } else if let (Some(sel), Some(px_pt)) = (self.selected_rect, ptr_px) {
                    let local_pt = (
                        (px_pt.0 - sel.x as f32).clamp(0.0, sel.width as f32),
                        (px_pt.1 - sel.y as f32).clamp(0.0, sel.height as f32),
                    );
                    let inside_sel = px_pt.0 >= sel.x as f32
                        && px_pt.0 <= sel.right() as f32
                        && px_pt.1 >= sel.y as f32
                        && px_pt.1 <= sel.bottom() as f32;

                    if let Some(tool) = self.active_tool {
                        if tool == AnnotationTool::Select {
                            if let Some((idx, handle)) = self.dragging_handle {
                                self.annotations.apply_handle_live(idx, handle, local_pt);
                                ctx.set_cursor_icon(CursorIcon::Crosshair);
                                if bg_resp.drag_stopped() {
                                    self.dragging_handle = None;
                                }
                            } else if let Some((idx, prev_pt)) = self.dragging_annotation {
                                let dx = local_pt.0 - prev_pt.0;
                                let dy = local_pt.1 - prev_pt.1;
                                if dx.abs() > 0.01 || dy.abs() > 0.01 {
                                    self.annotations.translate_live(idx, dx, dy);
                                    self.dragging_annotation = Some((idx, local_pt));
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
                                        .and_then(|it| it.hit_test_handle(local_pt, 8.0 * ppp))
                                        .map(|h| (idx, h))
                                });
                                let hit = self.annotations.hit_test(local_pt, 6.0 * ppp);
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
                                            self.pending_text = Some(PendingText {
                                                pos_local: *pos,
                                                content: content.clone(),
                                                font_size: *font_size,
                                                request_focus: true,
                                                edit_index: Some(idx),
                                            });
                                        }
                                    }
                                } else if bg_resp.clicked() {
                                    self.ann_context = None;
                                    self.selected_annotation = hit;
                                } else if bg_resp.drag_started_by(egui::PointerButton::Primary) {
                                    if let Some((idx, h)) = handle_hit {
                                        self.selected_annotation = Some(idx);
                                        self.annotations.snapshot_before_drag();
                                        self.dragging_handle = Some((idx, h));
                                    } else if let Some(idx) = hit {
                                        self.selected_annotation = Some(idx);
                                        self.annotations.snapshot_before_drag();
                                        self.dragging_annotation = Some((idx, local_pt));
                                    } else {
                                        self.selected_annotation = None;
                                    }
                                }
                            }
                        } else if tool == AnnotationTool::Eraser {
                            if inside_sel && bg_resp.hovered() && !ctx.is_pointer_over_egui() {
                                ctx.set_cursor_icon(CursorIcon::None);
                                eraser_reticle_pos = ptr_logical;
                                eraser_hover_idx = self.annotations.hit_test(local_pt, 12.0 * ppp);
                                if bg_resp.clicked() || ctx.input(|i| i.pointer.primary_down()) {
                                    if let Some(idx) = eraser_hover_idx {
                                        self.annotations.remove_at(idx);
                                        self.selected_annotation = None;
                                        eraser_hover_idx =
                                            self.annotations.hit_test(local_pt, 12.0 * ppp);
                                    }
                                }
                            } else {
                                ctx.set_cursor_icon(CursorIcon::Crosshair);
                            }
                        } else {
                            if bg_resp.hovered() {
                                ctx.set_cursor_icon(if tool == AnnotationTool::Text {
                                    CursorIcon::Text
                                } else {
                                    CursorIcon::Crosshair
                                });
                                if tool == AnnotationTool::StepNumber {
                                    if inside_sel && bg_resp.clicked() {
                                        let number = self.annotations.next_step_number();
                                        let mut item = AnnotationItem::new(
                                            self.active_color,
                                            self.stroke_px,
                                            AnnotationShape::StepNumber {
                                                center: local_pt,
                                                number,
                                                radius: 14.0,
                                            },
                                        );
                                        item.shadow = self.shadow_shapes;
                                        self.annotations.push(item);
                                    }
                                } else if tool == AnnotationTool::Text {
                                    if inside_sel && bg_resp.clicked() {
                                        self.pending_text = Some(PendingText {
                                            pos_local: local_pt,
                                            content: String::new(),
                                            font_size: self.text_font_size,
                                            request_focus: true,
                                            edit_index: None,
                                        });
                                    }
                                } else if inside_sel
                                    && self.draft_annotation.is_none()
                                    && bg_resp.drag_started_by(egui::PointerButton::Primary)
                                {
                                    let shift_down = ctx.input(|i| i.modifiers.shift);
                                    self.draft_annotation = Some(DraftAnnotation {
                                        tool,
                                        color: self.active_color,
                                        stroke_px: self.stroke_px,
                                        loupe_zoom: self.loupe_zoom,
                                        filled: self.filled_shapes,
                                        dashed: self.dashed_shapes,
                                        shadow: self.shadow_shapes,
                                        constrain_shift: shift_down,
                                        start_local: local_pt,
                                        current_local: local_pt,
                                        points_local: vec![local_pt],
                                    });
                                }
                            }

                            if let Some(draft) = &mut self.draft_annotation {
                                draft.current_local = local_pt;
                                draft.constrain_shift = ctx.input(|i| i.modifiers.shift);
                                if matches!(
                                    draft.tool,
                                    AnnotationTool::Freehand | AnnotationTool::Highlighter
                                ) {
                                    if let Some(last) = draft.points_local.last().copied() {
                                        let dx = local_pt.0 - last.0;
                                        let dy = local_pt.1 - last.1;
                                        if dx * dx + dy * dy >= 4.0 {
                                            draft.points_local.push(local_pt);
                                        }
                                    }
                                }
                                if bg_resp.drag_stopped() {
                                    if let Some(done_draft) = self.draft_annotation.take() {
                                        if let Some(item) = done_draft.to_item(sel) {
                                            self.annotations.push(item);
                                        }
                                    }
                                }
                            }
                        }
                    } else if let Some(start_ocr) = self.ocr_dragging_start {
                        if let OcrState::Ready { result, .. } = &self.ocr_state {
                            self.ocr_selected_span =
                                select_ocr_words_in_drag(&result.lines, start_ocr, local_pt);
                        }
                        ctx.set_cursor_icon(CursorIcon::Text);
                        if bg_resp.drag_stopped() {
                            self.ocr_dragging_start = None;
                        }
                    } else if bg_resp.hovered() && !ctx.is_pointer_over_egui() {
                        let ocr_hovered = inside_sel
                            && match &self.ocr_state {
                                OcrState::Ready { result, .. } => {
                                    point_hits_ocr_text(&result.lines, local_pt)
                                }
                                _ => false,
                            };

                        if ocr_hovered {
                            ctx.set_cursor_icon(CursorIcon::Text);
                            if bg_resp.drag_started_by(egui::PointerButton::Primary) {
                                self.ocr_dragging_start = Some(local_pt);
                                if let OcrState::Ready { result, .. } = &self.ocr_state {
                                    self.ocr_selected_span =
                                        select_ocr_words_in_drag(&result.lines, local_pt, local_pt);
                                }
                            }
                        } else if let Some(handle) = hit_test_resize_handle(sel, px_pt, 8.0 * ppp) {
                            ctx.set_cursor_icon(cursor_for_handle(handle));
                            if bg_resp.drag_started_by(egui::PointerButton::Primary) {
                                self.mode = SelectionMode::Adjusting {
                                    handle,
                                    start_rect: sel,
                                    start_px: px_pt,
                                };
                            }
                        } else {
                            ctx.set_cursor_icon(CursorIcon::Crosshair);
                            if bg_resp.drag_started_by(egui::PointerButton::Primary) {
                                self.clear_selection_extras();
                                self.mode = SelectionMode::Dragging {
                                    start_px: px_pt,
                                    current_px: px_pt,
                                };
                            } else if bg_resp.double_clicked() {
                                if let Ok(image) = self.cropped_annotated_image(sel) {
                                    let screen_rect = self.sel_screen_rect(sel);
                                    self.finish_with(
                                        &ctx,
                                        SnipAction::CopyImage { image, screen_rect },
                                    );
                                    return;
                                }
                            }
                        }
                    }
                }
            }
            SelectionMode::Adjusting {
                handle,
                start_rect,
                start_px,
            } => {
                if let Some(cur_px) = ptr_px {
                    let delta = (cur_px.0 - start_px.0, cur_px.1 - start_px.1);
                    self.selected_rect = Some(apply_resize_handle(
                        start_rect, handle, delta, bounds_w, bounds_h,
                    ));
                    self.clear_selection_extras();
                }
                ctx.set_cursor_icon(cursor_for_handle(handle));
                if bg_resp.drag_stopped() {
                    self.enter_selected_mode(&ctx);
                }
            }
        }

        let (cutout_px, is_selected) = match self.mode {
            SelectionMode::Hovering => (self.hovered_region, false),
            SelectionMode::Dragging { .. }
            | SelectionMode::Selected
            | SelectionMode::Adjusting { .. } => (self.selected_rect, true),
        };

        self.draw_scrim_and_cutout(
            painter,
            viewport_rect,
            cutout_px,
            eff_ppp_x,
            eff_ppp_y,
            is_selected,
        );

        if matches!(self.mode, SelectionMode::Selected) {
            if let Some(sel) = self.selected_rect {
                let fx_painter = ui.painter().clone();
                self.draw_annotations(&ctx, &fx_painter, sel, ppp);
                if let Some(eh_idx) = eraser_hover_idx {
                    if let Some(item) = self.annotations.items().get(eh_idx) {
                        let clipped = fx_painter.with_clip_rect(rect_px_to_egui(sel, ppp));
                        paint_eraser_target_highlight(&clipped, sel, item, ppp);
                    }
                }
                if let Some(rpos) = eraser_reticle_pos {
                    paint_eraser_reticle(&fx_painter, rpos, 12.0, eraser_hover_idx.is_some());
                }
                self.draw_pending_text_editor(&ctx, sel, ppp);
            }
        }

        if matches!(
            self.mode,
            SelectionMode::Hovering | SelectionMode::Dragging { .. }
        ) {
            if let (Some(ptr_l), Some(ptr_p)) = (ptr_logical, ptr_px) {
                self.draw_magnifier(painter, &tex, viewport_rect, ptr_l, ptr_p);
            }
        }

        if matches!(self.mode, SelectionMode::Selected) {
            let ocr_painter = ui.painter();
            self.draw_ocr_boxes_and_panel(&ctx, ocr_painter, viewport_rect, eff_ppp_x, eff_ppp_y);
            self.draw_toolbar(&ctx, ppp);

            if let Some((ann_idx, pos)) = self.ann_context {
                let mut close_ctx = false;
                egui::Area::new(egui::Id::unique("snip_ann_ctx_menu"))
                    .fixed_pos(pos)
                    .order(egui::Order::Foreground)
                    .show(&ctx, |ui| {
                        theme::floating_bar_frame().show(ui, |ui| {
                            ui.vertical(|ui| {
                                ui.spacing_mut().item_spacing.y = 4.0;
                                if theme::styled_button(
                                    ui,
                                    "删除标注 (Del)",
                                    ButtonTone::Danger,
                                    true,
                                )
                                .clicked()
                                {
                                    self.annotations.remove_at(ann_idx);
                                    self.selected_annotation = None;
                                    close_ctx = true;
                                }
                                if theme::styled_button(ui, "取消选中", ButtonTone::Secondary, true)
                                    .clicked()
                                {
                                    self.selected_annotation = None;
                                    close_ctx = true;
                                }
                            });
                        });
                    });
                if close_ctx {
                    self.ann_context = None;
                }
            }
        }
    }
}

fn format_hover_label(hit: &region_detect::DetectedRegion) -> String {
    if hit.process_name.is_empty() {
        hit.title.clone()
    } else if hit.title.is_empty() {
        hit.process_name.clone()
    } else {
        format!("{} - {}", hit.process_name, hit.title)
    }
}

fn rect_px_to_egui_in(
    r: Rect,
    viewport_rect: EguiRect,
    eff_ppp_x: f32,
    eff_ppp_y: f32,
) -> EguiRect {
    EguiRect::from_min_size(
        Pos2::new(
            viewport_rect.left() + r.x as f32 / eff_ppp_x,
            viewport_rect.top() + r.y as f32 / eff_ppp_y,
        ),
        Vec2::new(r.width as f32 / eff_ppp_x, r.height as f32 / eff_ppp_y),
    )
}

fn rect_px_to_egui(r: Rect, ppp: f32) -> EguiRect {
    EguiRect::from_min_size(
        Pos2::new(r.x as f32 / ppp, r.y as f32 / ppp),
        Vec2::new(r.width as f32 / ppp, r.height as f32 / ppp),
    )
}

fn handle_pos_logical(r: EguiRect, handle: ResizeHandle) -> Pos2 {
    match handle {
        ResizeHandle::TopLeft => r.left_top(),
        ResizeHandle::Top => Pos2::new(r.center().x, r.top()),
        ResizeHandle::TopRight => r.right_top(),
        ResizeHandle::Right => Pos2::new(r.right(), r.center().y),
        ResizeHandle::BottomRight => r.right_bottom(),
        ResizeHandle::Bottom => Pos2::new(r.center().x, r.bottom()),
        ResizeHandle::BottomLeft => r.left_bottom(),
        ResizeHandle::Left => Pos2::new(r.left(), r.center().y),
        ResizeHandle::Move => r.center(),
    }
}

fn cursor_for_handle(handle: ResizeHandle) -> CursorIcon {
    match handle {
        ResizeHandle::TopLeft | ResizeHandle::BottomRight => CursorIcon::ResizeNwSe,
        ResizeHandle::TopRight | ResizeHandle::BottomLeft => CursorIcon::ResizeNeSw,
        ResizeHandle::Top | ResizeHandle::Bottom => CursorIcon::ResizeVertical,
        ResizeHandle::Left | ResizeHandle::Right => CursorIcon::ResizeHorizontal,
        ResizeHandle::Move => CursorIcon::Move,
    }
}

fn crisp_hinting() -> HintingTarget {
    HintingTarget::Smooth(SmoothHinting {
        light: true,
        symmetric_rendering: true,
        preserve_linear_metrics: true,
    })
}

pub(crate) fn install_cjk_fonts(ctx: &egui::Context) {
    let mut fonts = FontDefinitions::default();

    let load_blob = |paths: &[(&str, u32)]| -> Option<(Blob, u32)> {
        for &(p, idx) in paths {
            if let Ok(bytes) = std::fs::read(p) {
                return Some((Arc::new(bytes) as Blob, idx));
            }
        }
        None
    };

    // 1. Latin / Digits primary: Segoe UI Variable with 3 crisp unhinted weights
    //    (400 regular, 500 medium, 620 semibold) for macOS-like smooth HiDPI shapes.
    let mut has_latin_regular = false;
    let mut has_latin_medium = false;
    let mut has_latin_semibold = false;
    if let Some((segoe_blob, _)) = load_blob(&[(r"C:\Windows\Fonts\SegUIVar.ttf", 0)]) {
        let make_segoe = |wght: f32, opsz: f32| {
            FontData::from_blob(Arc::clone(&segoe_blob), 0)
                .tweak(FontTweak {
                    scale: 1.03,
                    y_offset_factor: 0.0,
                    hinting: Some(false),
                    subpixel_binning: Some(true),
                    coords: VariationCoords::new([(b"wght", wght), (b"opsz", opsz)]),
                    ..Default::default()
                })
                .into()
        };
        fonts
            .font_data
            .insert("latin_regular".to_owned(), make_segoe(400.0, 14.0));
        fonts
            .font_data
            .insert("latin_medium".to_owned(), make_segoe(500.0, 14.0));
        fonts
            .font_data
            .insert("latin_semibold".to_owned(), make_segoe(620.0, 20.0));
        has_latin_regular = true;
        has_latin_medium = true;
        has_latin_semibold = true;
    } else {
        if let Some((blob, idx)) = load_blob(&[(r"C:\Windows\Fonts\segoeui.ttf", 0)]) {
            fonts.font_data.insert(
                "latin_regular".to_owned(),
                FontData::from_blob(blob, idx)
                    .tweak(FontTweak {
                        scale: 1.03,
                        y_offset_factor: 0.0,
                        hinting: Some(false),
                        subpixel_binning: Some(true),
                        ..Default::default()
                    })
                    .into(),
            );
            has_latin_regular = true;
        }
        if let Some((blob, idx)) = load_blob(&[
            (r"C:\Windows\Fonts\seguisb.ttf", 0),
            (r"C:\Windows\Fonts\segoeuib.ttf", 0),
        ]) {
            fonts.font_data.insert(
                "latin_semibold".to_owned(),
                FontData::from_blob(blob, idx)
                    .tweak(FontTweak {
                        scale: 1.03,
                        y_offset_factor: 0.0,
                        hinting: Some(false),
                        subpixel_binning: Some(true),
                        ..Default::default()
                    })
                    .into(),
            );
            has_latin_semibold = true;
        }
    }

    // 2. CJK primary: Noto Sans SC variable font with PingFang-inspired weights (380 / 500 / 600)
    //    and unhinted smooth anti-aliased outlines; fallback to YaHei UI when unavailable.
    let mut has_cjk_regular = false;
    let mut has_cjk_medium = false;
    let mut has_cjk_semibold = false;
    if let Some((noto_blob, _)) = load_blob(&[(r"C:\Windows\Fonts\NotoSansSC-VF.ttf", 0)]) {
        let make_noto = |wght: f32| {
            FontData::from_blob(Arc::clone(&noto_blob), 0)
                .tweak(FontTweak {
                    scale: 0.96,
                    y_offset_factor: -0.02,
                    hinting: Some(false),
                    subpixel_binning: Some(true),
                    coords: VariationCoords::new([(b"wght", wght)]),
                    ..Default::default()
                })
                .into()
        };
        fonts
            .font_data
            .insert("cjk_regular".to_owned(), make_noto(380.0));
        fonts
            .font_data
            .insert("cjk_medium".to_owned(), make_noto(500.0));
        fonts
            .font_data
            .insert("cjk_semibold".to_owned(), make_noto(600.0));
        has_cjk_regular = true;
        has_cjk_medium = true;
        has_cjk_semibold = true;
    } else if let Some((blob, idx)) = load_blob(&[
        (r"C:\Windows\Fonts\msyh.ttc", 1),
        (r"C:\Windows\Fonts\simhei.ttf", 0),
    ]) {
        fonts.font_data.insert(
            "cjk_regular".to_owned(),
            FontData::from_blob(blob, idx)
                .tweak(FontTweak {
                    scale: 0.96,
                    y_offset_factor: 0.01,
                    hinting: Some(false),
                    subpixel_binning: Some(true),
                    ..Default::default()
                })
                .into(),
        );
        has_cjk_regular = true;
        if let Some((b_blob, b_idx)) = load_blob(&[(r"C:\Windows\Fonts\msyhbd.ttc", 1)]) {
            fonts.font_data.insert(
                "cjk_semibold".to_owned(),
                FontData::from_blob(b_blob, b_idx)
                    .tweak(FontTweak {
                        scale: 0.96,
                        y_offset_factor: 0.01,
                        hinting: Some(false),
                        subpixel_binning: Some(true),
                        ..Default::default()
                    })
                    .into(),
            );
            has_cjk_semibold = true;
        }
    }

    let has_mono = if let Some((blob, idx)) = load_blob(&[
        (r"C:\Windows\Fonts\CascadiaMono.ttf", 0),
        (r"C:\Windows\Fonts\consola.ttf", 0),
    ]) {
        fonts.font_data.insert(
            "ui_mono".to_owned(),
            FontData::from_blob(blob, idx)
                .tweak(FontTweak {
                    scale: 0.95,
                    hinting: Some(false),
                    subpixel_binning: Some(true),
                    ..Default::default()
                })
                .into(),
        );
        true
    } else {
        false
    };

    let has_icons = if let Some((blob, idx)) = load_blob(&[
        (r"C:\Windows\Fonts\SegoeIcons.ttf", 0),
        (r"C:\Windows\Fonts\segmdl2.ttf", 0),
    ]) {
        fonts.font_data.insert(
            "win_fluent_icons".to_owned(),
            FontData::from_blob(blob, idx)
                .tweak(FontTweak {
                    y_offset_factor: 0.02,
                    hinting: Some(true),
                    hinting_target: crisp_hinting(),
                    ..Default::default()
                })
                .into(),
        );
        true
    } else {
        false
    };

    // Assemble Proportional chain: Latin/Digits -> CJK -> default fallback -> icons.
    let prop_family = fonts.families.entry(FontFamily::Proportional).or_default();
    let mut prop_prefix = Vec::new();
    if has_latin_regular {
        prop_prefix.push("latin_regular".to_owned());
    }
    if has_cjk_regular {
        prop_prefix.push("cjk_regular".to_owned());
    }
    prop_prefix.append(prop_family);
    *prop_family = prop_prefix;
    if has_icons {
        prop_family.push("win_fluent_icons".to_owned());
    }

    // Assemble Monospace chain: Mono -> Latin -> CJK -> default fallback.
    let mono_family = fonts.families.entry(FontFamily::Monospace).or_default();
    let mut mono_prefix = Vec::new();
    if has_mono {
        mono_prefix.push("ui_mono".to_owned());
    }
    if has_latin_regular {
        mono_prefix.push("latin_regular".to_owned());
    }
    if has_cjk_regular {
        mono_prefix.push("cjk_regular".to_owned());
    }
    mono_prefix.append(mono_family);
    *mono_family = mono_prefix;

    // Assemble Medium chain for crisp UI row titles & pills.
    let mut medium_chain = Vec::new();
    if has_latin_medium {
        medium_chain.push("latin_medium".to_owned());
    }
    if has_cjk_medium {
        medium_chain.push("cjk_medium".to_owned());
    }
    if has_latin_regular {
        medium_chain.push("latin_regular".to_owned());
    }
    if has_cjk_regular {
        medium_chain.push("cjk_regular".to_owned());
    }
    if has_icons {
        medium_chain.push("win_fluent_icons".to_owned());
    }
    if medium_chain.is_empty() {
        medium_chain = fonts
            .families
            .get(&FontFamily::Proportional)
            .cloned()
            .unwrap_or_default();
    }
    fonts
        .families
        .insert(FontFamily::Name("medium".into()), medium_chain);

    // Assemble Semibold chain for page titles & primary headers.
    let mut bold_chain = Vec::new();
    if has_latin_semibold {
        bold_chain.push("latin_semibold".to_owned());
    }
    if has_cjk_semibold {
        bold_chain.push("cjk_semibold".to_owned());
    }
    if has_latin_medium {
        bold_chain.push("latin_medium".to_owned());
    }
    if has_cjk_medium {
        bold_chain.push("cjk_medium".to_owned());
    }
    if has_latin_regular {
        bold_chain.push("latin_regular".to_owned());
    }
    if has_cjk_regular {
        bold_chain.push("cjk_regular".to_owned());
    }
    if has_icons {
        bold_chain.push("win_fluent_icons".to_owned());
    }
    if bold_chain.is_empty() {
        bold_chain = fonts
            .families
            .get(&FontFamily::Proportional)
            .cloned()
            .unwrap_or_default();
    }
    fonts
        .families
        .insert(FontFamily::Name("semibold".into()), bold_chain);

    if has_icons {
        fonts.families.insert(
            FontFamily::Name("fluent_icons".into()),
            vec!["win_fluent_icons".to_owned()],
        );
    } else {
        let fallback = fonts
            .families
            .get(&FontFamily::Proportional)
            .cloned()
            .unwrap_or_default();
        fonts
            .families
            .insert(FontFamily::Name("fluent_icons".into()), fallback);
    }

    ctx.set_fonts(fonts);
}

pub(crate) fn tool_to_icon(tool: AnnotationTool) -> IconKind {
    match tool {
        AnnotationTool::Select => IconKind::Select,
        AnnotationTool::Rectangle => IconKind::Rect,
        AnnotationTool::Ellipse => IconKind::Ellipse,
        AnnotationTool::Arrow => IconKind::Arrow,
        AnnotationTool::Freehand => IconKind::Brush,
        AnnotationTool::Highlighter => IconKind::Highlighter,
        AnnotationTool::Mosaic => IconKind::Mosaic,
        AnnotationTool::Blur => IconKind::Blur,
        AnnotationTool::Spotlight => IconKind::Spotlight,
        AnnotationTool::Loupe => IconKind::Loupe,
        AnnotationTool::Text => IconKind::Text,
        AnnotationTool::StepNumber => IconKind::StepNumber,
        AnnotationTool::Eraser => IconKind::Eraser,
    }
}

pub(crate) fn paint_eraser_target_highlight(
    painter: &egui::Painter,
    sel: Rect,
    item: &AnnotationItem,
    ppp: f32,
) {
    let (x0, y0, x1, y1) = item.bounding_rect();
    let br = EguiRect::from_min_max(
        Pos2::new((sel.x as f32 + x0) / ppp, (sel.y as f32 + y0) / ppp),
        Pos2::new((sel.x as f32 + x1) / ppp, (sel.y as f32 + y1) / ppp),
    )
    .expand(4.0);
    painter.rect_filled(
        br,
        CornerRadius::same(4),
        Color32::from_rgba_unmultiplied(196, 43, 28, 28),
    );
    painter.rect_stroke(
        br,
        CornerRadius::same(4),
        Stroke::new(1.6, theme::DANGER),
        StrokeKind::Outside,
    );
}

pub(crate) fn paint_eraser_reticle(painter: &egui::Painter, center: Pos2, radius: f32, hit: bool) {
    let fill_a = if hit { 48 } else { 22 };
    painter.circle_filled(
        center,
        radius,
        Color32::from_rgba_unmultiplied(196, 43, 28, fill_a),
    );
    painter.circle_stroke(
        center,
        radius + 1.0,
        Stroke::new(2.0, Color32::from_rgba_unmultiplied(255, 255, 255, 230)),
    );
    painter.circle_stroke(center, radius, Stroke::new(1.6, theme::DANGER));
    painter.circle_filled(center, 1.8, theme::DANGER);
}

pub(crate) fn paint_annotation_item(
    painter: &egui::Painter,
    sel: Rect,
    item: &AnnotationItem,
    ppp: f32,
    is_selected: bool,
    is_draft: bool,
) {
    let to_pos = |lx: f32, ly: f32| Pos2::new((sel.x as f32 + lx) / ppp, (sel.y as f32 + ly) / ppp);
    let col =
        Color32::from_rgba_unmultiplied(item.color.r, item.color.g, item.color.b, item.color.a);
    let stroke_w = (item.stroke_px / ppp).max(1.0);
    let stroke = Stroke::new(stroke_w, col);
    let shadow_col = Color32::from_rgba_unmultiplied(0, 0, 0, 110);
    let shadow_off = Vec2::splat(2.0 / ppp);

    let paint_dashed_seg = |p0: Pos2, p1: Pos2, st: Stroke| {
        let delta = p1 - p0;
        let len = delta.length();
        if len < 0.5 {
            return;
        }
        let dir = delta / len;
        let dash = (stroke_w * 3.0).max(6.0);
        let gap = (stroke_w * 2.0).max(4.0);
        let mut t = 0.0_f32;
        while t < len {
            let e = (t + dash).min(len);
            painter.line_segment([p0 + dir * t, p0 + dir * e], st);
            t += dash + gap;
        }
    };

    let paint_shape_pass = |offset: Vec2, pass_col: Color32, pass_stroke: Stroke| match &item.shape
    {
        AnnotationShape::Rectangle { rect, filled } => {
            let r = EguiRect::from_min_max(
                to_pos(rect.x as f32, rect.y as f32) + offset,
                to_pos(rect.right() as f32, rect.bottom() as f32) + offset,
            );
            if *filled {
                painter.rect_filled(r, CornerRadius::ZERO, pass_col);
            } else if item.dashed {
                paint_dashed_seg(r.left_top(), r.right_top(), pass_stroke);
                paint_dashed_seg(r.right_top(), r.right_bottom(), pass_stroke);
                paint_dashed_seg(r.right_bottom(), r.left_bottom(), pass_stroke);
                paint_dashed_seg(r.left_bottom(), r.left_top(), pass_stroke);
            } else {
                painter.rect_stroke(r, CornerRadius::ZERO, pass_stroke, StrokeKind::Inside);
            }
        }
        AnnotationShape::Ellipse { rect, filled } => {
            let r = EguiRect::from_min_max(
                to_pos(rect.x as f32, rect.y as f32) + offset,
                to_pos(rect.right() as f32, rect.bottom() as f32) + offset,
            );
            if *filled {
                painter.add(egui::Shape::ellipse_filled(
                    r.center(),
                    r.size() * 0.5,
                    pass_col,
                ));
            } else if item.dashed {
                let rad = r.size() * 0.5;
                let steps = 36_usize;
                for k in (0..steps).step_by(2) {
                    let a0 = (k as f32 / steps as f32) * std::f32::consts::TAU;
                    let a1 = ((k + 1) as f32 / steps as f32) * std::f32::consts::TAU;
                    let p0 = r.center() + Vec2::new(rad.x * a0.cos(), rad.y * a0.sin());
                    let p1 = r.center() + Vec2::new(rad.x * a1.cos(), rad.y * a1.sin());
                    painter.line_segment([p0, p1], pass_stroke);
                }
            } else {
                painter.add(egui::Shape::ellipse_stroke(
                    r.center(),
                    r.size() * 0.5,
                    pass_stroke,
                ));
            }
        }
        AnnotationShape::Arrow { start, end } => {
            let p0 = to_pos(start.0, start.1) + offset;
            let p1 = to_pos(end.0, end.1) + offset;
            let delta = p1 - p0;
            let len = delta.length();
            if len < 1.0 {
                return;
            }
            let dir = delta / len;
            let perp = Vec2::new(-dir.y, dir.x);
            let head_len = ((item.stroke_px * 4.5).max(14.0) / ppp).min(len * 0.65);
            let head_half_w = (item.stroke_px * 2.4).max(7.5) / ppp;
            let shaft_end = p1 - dir * (head_len * 0.65);
            let base = p1 - dir * head_len;
            if item.dashed {
                paint_dashed_seg(p0, shaft_end, pass_stroke);
            } else {
                painter.line_segment([p0, shaft_end], pass_stroke);
            }
            painter.add(egui::Shape::convex_polygon(
                vec![p1, base + perp * head_half_w, base - perp * head_half_w],
                pass_col,
                Stroke::NONE,
            ));
        }
        AnnotationShape::Freehand { points } => {
            if points.len() >= 2 {
                let smoothed = smooth_polyline(points, 2);
                if item.dashed {
                    for pair in smoothed.windows(2) {
                        paint_dashed_seg(
                            to_pos(pair[0].0, pair[0].1) + offset,
                            to_pos(pair[1].0, pair[1].1) + offset,
                            pass_stroke,
                        );
                    }
                } else {
                    let pts: Vec<Pos2> = smoothed
                        .iter()
                        .map(|&(x, y)| to_pos(x, y) + offset)
                        .collect();
                    painter.add(egui::Shape::line(pts, pass_stroke));
                }
            }
        }
        AnnotationShape::Highlighter { points } => {
            if offset == Vec2::ZERO && points.len() >= 2 {
                let smoothed = smooth_polyline(points, 2);
                let pts: Vec<Pos2> = smoothed.iter().map(|&(x, y)| to_pos(x, y)).collect();
                let hl_col =
                    Color32::from_rgba_unmultiplied(item.color.r, item.color.g, item.color.b, 96);
                let hl_stroke =
                    Stroke::new(((item.stroke_px * 4.8).max(14.0) / ppp).max(6.0), hl_col);
                painter.add(egui::Shape::line(pts, hl_stroke));
            }
        }
        AnnotationShape::Spotlight { rect, dim_alpha } => {
            if offset == Vec2::ZERO {
                let crop_r = EguiRect::from_min_max(
                    to_pos(0.0, 0.0),
                    to_pos(sel.width as f32, sel.height as f32),
                );
                let focus = EguiRect::from_min_max(
                    to_pos(rect.x as f32, rect.y as f32),
                    to_pos(rect.right() as f32, rect.bottom() as f32),
                )
                .intersect(crop_r);
                let scrim = Color32::from_black_alpha((*dim_alpha).max(40));
                if focus.width() > 1.0 && focus.height() > 1.0 {
                    if focus.top() > crop_r.top() {
                        painter.rect_filled(
                            EguiRect::from_min_max(
                                crop_r.min,
                                Pos2::new(crop_r.max.x, focus.top()),
                            ),
                            CornerRadius::ZERO,
                            scrim,
                        );
                    }
                    if focus.bottom() < crop_r.bottom() {
                        painter.rect_filled(
                            EguiRect::from_min_max(
                                Pos2::new(crop_r.min.x, focus.bottom()),
                                crop_r.max,
                            ),
                            CornerRadius::ZERO,
                            scrim,
                        );
                    }
                    if focus.left() > crop_r.left() {
                        painter.rect_filled(
                            EguiRect::from_min_max(
                                Pos2::new(crop_r.min.x, focus.top()),
                                Pos2::new(focus.left(), focus.bottom()),
                            ),
                            CornerRadius::ZERO,
                            scrim,
                        );
                    }
                    if focus.right() < crop_r.right() {
                        painter.rect_filled(
                            EguiRect::from_min_max(
                                Pos2::new(focus.right(), focus.top()),
                                Pos2::new(crop_r.max.x, focus.bottom()),
                            ),
                            CornerRadius::ZERO,
                            scrim,
                        );
                    }
                    painter.rect_stroke(
                        focus,
                        CornerRadius::ZERO,
                        Stroke::new(1.5, Color32::from_rgba_unmultiplied(255, 255, 255, 196)),
                        StrokeKind::Inside,
                    );
                } else {
                    painter.rect_filled(crop_r, CornerRadius::ZERO, scrim);
                }
            }
        }
        AnnotationShape::Mosaic { rect, .. } | AnnotationShape::Blur { rect, .. } => {
            if offset == Vec2::ZERO && (is_selected || is_draft) {
                let r = EguiRect::from_min_max(
                    to_pos(rect.x as f32, rect.y as f32),
                    to_pos(rect.right() as f32, rect.bottom() as f32),
                );
                painter.rect_stroke(
                    r,
                    CornerRadius::ZERO,
                    Stroke::new(
                        1.5,
                        if is_selected {
                            theme::ACCENT
                        } else {
                            theme::ACCENT_RING
                        },
                    ),
                    StrokeKind::Inside,
                );
            }
        }
        AnnotationShape::Text {
            pos,
            content,
            font_size,
        } => {
            let p = to_pos(pos.0, pos.1) + offset;
            let fs = (*font_size / ppp).max(11.0);
            if offset == Vec2::ZERO {
                painter.text(
                    p + Vec2::splat(1.0),
                    Align2::LEFT_TOP,
                    content,
                    FontId::proportional(fs),
                    Color32::from_rgba_unmultiplied(15, 23, 42, 145),
                );
            }
            painter.text(
                p,
                Align2::LEFT_TOP,
                content,
                FontId::proportional(fs),
                pass_col,
            );
        }
        AnnotationShape::StepNumber {
            center,
            number,
            radius,
        } => {
            let c = to_pos(center.0, center.1) + offset;
            let rad = (*radius / ppp).max(8.0);
            painter.circle_filled(c, rad, pass_col);
            if offset == Vec2::ZERO {
                painter.circle_stroke(c, rad, Stroke::new(1.5, Color32::WHITE));
                let luma = 0.299 * (item.color.r as f32)
                    + 0.587 * (item.color.g as f32)
                    + 0.114 * (item.color.b as f32);
                let text_col = if luma > 180.0 {
                    theme::TEXT_PRIMARY
                } else {
                    Color32::WHITE
                };
                painter.text(
                    c,
                    Align2::CENTER_CENTER,
                    number.to_string(),
                    FontId::proportional((rad * 1.25).max(11.0)),
                    text_col,
                );
            }
        }
        AnnotationShape::Loupe {
            source,
            target,
            radius,
            zoom,
        } => {
            if offset == Vec2::ZERO && (is_selected || is_draft) {
                let r_px = (radius.clamp(32.0, 180.0) / ppp).max(12.0);
                let sr_px = ((r_px / zoom.clamp(1.5, 5.0)).clamp(6.0, r_px * 0.7)).max(6.0);
                let sc = to_pos(source.0, source.1);
                let tc = to_pos(target.0, target.1);
                let hl_col = if is_selected { theme::ACCENT } else { pass_col };
                painter.circle_stroke(sc, sr_px, Stroke::new(1.5, hl_col));
                if (tc - sc).length() > r_px * 0.45 {
                    paint_dashed_seg(sc, tc, Stroke::new(1.2, hl_col));
                }
                painter.circle_stroke(tc, r_px, Stroke::new(1.6, hl_col));
            }
        }
    };

    if item.shadow {
        paint_shape_pass(shadow_off, shadow_col, Stroke::new(stroke_w, shadow_col));
    }
    paint_shape_pass(Vec2::ZERO, col, stroke);

    if is_selected
        && !matches!(
            item.shape,
            AnnotationShape::Mosaic { .. } | AnnotationShape::Blur { .. }
        )
    {
        let (x0, y0, x1, y1) = item.bounding_rect();
        let br = EguiRect::from_min_max(to_pos(x0, y0), to_pos(x1, y1)).expand(3.0);
        painter.rect_stroke(
            br,
            CornerRadius::same(3),
            Stroke::new(1.2, theme::ACCENT),
            StrokeKind::Outside,
        );
        for (_, hpos) in item.handles() {
            let hp = to_pos(hpos.0, hpos.1);
            painter.circle_filled(hp, 4.0, Color32::WHITE);
            painter.circle_stroke(hp, 4.0, Stroke::new(1.4, theme::ACCENT));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compact_toolbar_grouping_covers_all_tools_and_shrinks_width() {
        assert!(estimated_snip_toolbar_width(false) <= 540.0);
        assert!(estimated_snip_toolbar_width(true) <= 600.0);

        assert_eq!(
            tool_slot_group(AnnotationTool::Rectangle),
            Some(ToolSlotGroup::Shape)
        );
        assert_eq!(
            tool_slot_group(AnnotationTool::Ellipse),
            Some(ToolSlotGroup::Shape)
        );
        assert_eq!(
            tool_slot_group(AnnotationTool::Select),
            Some(ToolSlotGroup::Shape)
        );
        assert_eq!(
            tool_slot_group(AnnotationTool::Freehand),
            Some(ToolSlotGroup::Draw)
        );
        assert_eq!(
            tool_slot_group(AnnotationTool::Highlighter),
            Some(ToolSlotGroup::Draw)
        );
        assert_eq!(
            tool_slot_group(AnnotationTool::Mosaic),
            Some(ToolSlotGroup::Focus)
        );
        assert_eq!(
            tool_slot_group(AnnotationTool::Blur),
            Some(ToolSlotGroup::Focus)
        );
        assert_eq!(
            tool_slot_group(AnnotationTool::Spotlight),
            Some(ToolSlotGroup::Focus)
        );
        assert_eq!(
            tool_slot_group(AnnotationTool::Loupe),
            Some(ToolSlotGroup::Focus)
        );
        assert_eq!(
            tool_slot_group(AnnotationTool::Text),
            Some(ToolSlotGroup::Text)
        );
        assert_eq!(
            tool_slot_group(AnnotationTool::StepNumber),
            Some(ToolSlotGroup::Text)
        );
        assert_eq!(tool_slot_group(AnnotationTool::Arrow), None);
        assert_eq!(tool_slot_group(AnnotationTool::Eraser), None);
    }
}
