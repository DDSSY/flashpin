use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Once};

use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::{
    DwmSetWindowAttribute, DWMNCRP_ENABLED, DWMWA_BORDER_COLOR, DWMWA_NCRENDERING_POLICY,
    DWMWA_USE_IMMERSIVE_DARK_MODE, DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND,
};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, BitBlt, CreateCompatibleBitmap, CreateCompatibleDC, CreateFontW, CreatePen,
    CreateSolidBrush, DeleteDC, DeleteObject, DrawTextW, EndPaint, FillRect, GetMonitorInfoW,
    InvalidateRect, MonitorFromPoint, RoundRect, ScreenToClient, SelectObject, SetBkMode,
    SetTextColor, CLEARTYPE_QUALITY, CLIP_DEFAULT_PRECIS, DEFAULT_CHARSET, DEFAULT_PITCH,
    DT_CALCRECT, DT_CENTER, DT_LEFT, DT_NOPREFIX, DT_RIGHT, DT_SINGLELINE, DT_VCENTER, FF_SWISS,
    MONITORINFO, MONITOR_DEFAULTTONEAREST, OUT_DEFAULT_PRECIS, PAINTSTRUCT, PS_SOLID, SRCCOPY,
    TRANSPARENT,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::VK_ESCAPE;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetClientRect, GetCursorPos,
    GetMessageW, GetWindowLongPtrW, GetWindowRect, IsWindow, KillTimer, LoadCursorW, PostMessageW,
    PostQuitMessage, RegisterClassW, SetCursor, SetForegroundWindow, SetTimer, SetWindowLongPtrW,
    SetWindowPos, TranslateMessage, GWLP_USERDATA, HWND_TOPMOST, IDC_ARROW, MA_NOACTIVATE, MSG,
    SWP_NOACTIVATE, SWP_SHOWWINDOW, WM_ACTIVATE, WM_CLOSE, WM_ERASEBKGND, WM_KEYDOWN, WM_KILLFOCUS,
    WM_LBUTTONUP, WM_MOUSEACTIVATE, WM_MOUSEMOVE, WM_NCDESTROY, WM_PAINT, WM_RBUTTONUP,
    WM_SETCURSOR, WM_TIMER, WNDCLASSW, WS_CLIPCHILDREN, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW,
    WS_EX_TOPMOST, WS_POPUP,
};

const MAIN_MENU_CLASS: PCWSTR = w!("FlashPinPinMenuClass");
const SUB_MENU_CLASS: PCWSTR = w!("FlashPinPinSubMenuClass");

static REGISTER_CLASSES: Once = Once::new();
static ACTIVE_PIN_MENU_HWND: AtomicIsize = AtomicIsize::new(0);

#[derive(Debug, Clone)]
pub enum PinMenuAction {
    CopyImage,
    SaveAs,
    ToggleOcrPanel,
    AiTranslate,
    ToggleInlineTranslate,
    CopyAllText,
    CopyParagraphs,
    CopyTableTsv,
    AutoRedact,
    ToggleOcrBoxes,
    RerunOcr,
    EditNote,
    Annotate,
    Crop,
    ToggleColorPick,
    Rotate90,
    FlipH,
    FlipV,
    ToggleBeautify,
    ToggleWatermark,
    ResetView,
    ToggleTopmost,
    ToggleCollapse,
    ToggleClickThrough,
    ToggleCompareMode,
    SetOpacity(f32),
    SetScale(f32),
    ClosePin,
}

#[derive(Debug, Clone)]
pub struct PinMenuSpec {
    pub has_ocr: bool,
    pub ocr_running: bool,
    pub can_ocr: bool,
    pub show_ocr_panel: bool,
    pub ocr_error: Option<String>,
    pub inline_overlay: bool,
    pub inline_running: bool,
    pub inline_done: usize,
    pub inline_total: usize,
    pub show_ocr_boxes: bool,
    pub has_note: bool,
    pub annotating: bool,
    pub crop_mode: bool,
    pub color_pick_mode: bool,
    pub beautify_enabled: bool,
    pub watermark_enabled: bool,
    pub compare_mode: bool,
    pub always_on_top: bool,
    pub collapsed: bool,
    pub click_through: bool,
    pub opacity: f32,
    pub scale: f32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SubmenuId {
    TextTools,
    Transform,
    Opacity,
    ScaleDisplay,
}

#[derive(Debug, Clone)]
struct QuickTileLayout {
    rect: RECT,
    icon: &'static str,
    label: &'static str,
    active: bool,
    danger: bool,
    action: PinMenuAction,
}

#[derive(Debug, Clone)]
enum RowKind {
    Action { action: PinMenuAction },
    Submenu { submenu: SubmenuId },
    Separator,
    Banner,
}

#[derive(Debug, Clone)]
struct MenuRowLayout {
    rect: RECT,
    kind: RowKind,
    icon: &'static str,
    checked: bool,
    label: String,
    right_hint: String,
    pill_badge: Option<String>,
    enabled: bool,
    danger: bool,
}

#[derive(Debug, Clone)]
struct MenuSurfaceLayout {
    width: i32,
    height: i32,
    pad_x: i32,
    pad_y: i32,
    quick_tiles: Vec<QuickTileLayout>,
    quick_divider_y: Option<i32>,
    rows: Vec<MenuRowLayout>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum HoverTarget {
    Tile(usize),
    Row(usize),
}

struct MainMenuState {
    spec: PinMenuSpec,
    scale: f32,
    layout: MenuSurfaceLayout,
    hovered: Option<HoverTarget>,
    open_submenu: Option<(SubmenuId, HWND)>,
    tx: Sender<PinMenuAction>,
    ctx_repaint: egui::Context,
    open_flag: Arc<AtomicBool>,
    dispatched: bool,
}

struct SubMenuState {
    main_hwnd: HWND,
    scale: f32,
    layout: MenuSurfaceLayout,
    hovered_row: Option<usize>,
    tx: Sender<PinMenuAction>,
    ctx_repaint: egui::Context,
}

pub fn close_active_pin_menu() {
    let raw = ACTIVE_PIN_MENU_HWND.swap(0, Ordering::AcqRel);
    if raw != 0 {
        let hwnd = HWND(raw as *mut c_void);
        if unsafe { IsWindow(Some(hwnd)).as_bool() } {
            unsafe {
                let _ = PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
            }
        }
    }
}

pub fn open_pin_context_menu(
    anchor_px: (i32, i32),
    spec: PinMenuSpec,
    open_flag: Arc<AtomicBool>,
    tx: Sender<PinMenuAction>,
    ctx_repaint: egui::Context,
) {
    close_active_pin_menu();
    open_flag.store(true, Ordering::Release);

    std::thread::spawn(move || {
        run_pin_menu_thread(anchor_px, spec, open_flag, tx, ctx_repaint);
    });
}

fn ensure_window_classes() {
    REGISTER_CLASSES.call_once(|| unsafe {
        let Ok(hmod) = GetModuleHandleW(None) else {
            return;
        };
        let main_wc = WNDCLASSW {
            lpfnWndProc: Some(main_menu_wnd_proc),
            hInstance: hmod.into(),
            lpszClassName: MAIN_MENU_CLASS,
            ..Default::default()
        };
        let _ = RegisterClassW(&main_wc);

        let sub_wc = WNDCLASSW {
            lpfnWndProc: Some(sub_menu_wnd_proc),
            hInstance: hmod.into(),
            lpszClassName: SUB_MENU_CLASS,
            ..Default::default()
        };
        let _ = RegisterClassW(&sub_wc);
    });
}

fn apply_win11_menu_chrome(hwnd: HWND) {
    unsafe {
        let dark_mode: i32 = 0;
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_USE_IMMERSIVE_DARK_MODE,
            &dark_mode as *const i32 as *const _,
            std::mem::size_of::<i32>() as u32,
        );
        let ncrp = DWMNCRP_ENABLED.0 as u32;
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_NCRENDERING_POLICY,
            &ncrp as *const u32 as *const _,
            std::mem::size_of::<u32>() as u32,
        );
        let corner = DWMWCP_ROUND.0 as u32;
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_WINDOW_CORNER_PREFERENCE,
            &corner as *const u32 as *const _,
            std::mem::size_of::<u32>() as u32,
        );
        let border = COLORREF(0x00E8_E4E2);
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_BORDER_COLOR,
            &border as *const COLORREF as *const _,
            std::mem::size_of::<COLORREF>() as u32,
        );
    }
}

fn monitor_work_area_at(pt: POINT) -> RECT {
    unsafe {
        let hmon = MonitorFromPoint(pt, MONITOR_DEFAULTTONEAREST);
        let mut mi = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        if GetMonitorInfoW(hmon, &mut mi).as_bool() {
            mi.rcWork
        } else {
            RECT {
                left: 0,
                top: 0,
                right: 1920,
                bottom: 1080,
            }
        }
    }
}

fn clamp_popup_origin(anchor: (i32, i32), width: i32, height: i32, work: RECT) -> (i32, i32) {
    let min_x = work.left + 4;
    let max_x = (work.right - width - 4).max(min_x);
    let min_y = work.top + 4;
    let max_y = (work.bottom - height - 4).max(min_y);

    let x = if anchor.0 + width <= work.right - 4 {
        anchor.0.max(min_x)
    } else {
        (anchor.0 - width).clamp(min_x, max_x)
    };
    let y = if anchor.1 + height <= work.bottom - 4 {
        anchor.1.max(min_y)
    } else {
        (anchor.1 - height).clamp(min_y, max_y)
    };
    (x, y)
}

fn submenu_origin_for_parent_row(
    main_rect: RECT,
    row_rect_client: RECT,
    sub_width: i32,
    sub_height: i32,
    pad_y: i32,
    work: RECT,
) -> (i32, i32) {
    let gap = 4;
    let try_right = main_rect.right + gap;
    let x = if try_right + sub_width <= work.right - 4 {
        try_right
    } else {
        (main_rect.left - sub_width - gap).max(work.left + 4)
    };
    let raw_y = main_rect.top + row_rect_client.top - pad_y;
    let min_y = work.top + 4;
    let max_y = (work.bottom - sub_height - 4).max(min_y);
    (x, raw_y.clamp(min_y, max_y))
}

fn px(logical: i32, scale: f32) -> i32 {
    (logical as f32 * scale).round() as i32
}

fn nearest_preset_match(cur: f32, presets: &[f32]) -> usize {
    presets
        .iter()
        .enumerate()
        .min_by(|(_, a), (_, b)| ((*a - cur).abs()).total_cmp(&((*b - cur).abs())))
        .map(|(idx, _)| idx)
        .unwrap_or(0)
}

fn build_main_menu_layout(spec: &PinMenuSpec, scale: f32) -> MenuSurfaceLayout {
    let width = px(258, scale);
    let pad_x = px(8, scale);
    let pad_y = px(8, scale);
    let inner_w = width - pad_x * 2;

    let tile_h = px(50, scale);
    let tile_gap = px(5, scale);
    let tile_count = 5_i32;
    let tile_w = (inner_w - tile_gap * (tile_count - 1)) / tile_count;
    let tile_defs: [(&'static str, &'static str, bool, bool, PinMenuAction); 5] = [
        ("\u{E8C8}", "复制", false, false, PinMenuAction::CopyImage),
        ("\u{E74E}", "保存", false, false, PinMenuAction::SaveAs),
        (
            "\u{E70F}",
            "标注",
            spec.annotating,
            false,
            PinMenuAction::Annotate,
        ),
        (
            "\u{E718}",
            "置顶",
            spec.always_on_top,
            false,
            PinMenuAction::ToggleTopmost,
        ),
        ("\u{E711}", "关闭", false, true, PinMenuAction::ClosePin),
    ];

    let mut quick_tiles = Vec::with_capacity(5);
    let mut tx = pad_x;
    for (idx, (icon, label, active, danger, action)) in tile_defs.into_iter().enumerate() {
        let w_here = if idx == 4 {
            (width - pad_x) - tx
        } else {
            tile_w
        };
        quick_tiles.push(QuickTileLayout {
            rect: RECT {
                left: tx,
                top: pad_y,
                right: tx + w_here,
                bottom: pad_y + tile_h,
            },
            icon,
            label,
            active,
            danger,
            action,
        });
        tx += w_here + tile_gap;
    }

    let quick_divider_y = Some(pad_y + tile_h + px(6, scale));
    let mut rb = RowBuilder::new(width, pad_x, pad_y + tile_h + px(12, scale), scale);

    if let Some(err) = &spec.ocr_error {
        rb.push_banner(
            px(26, scale),
            px(2, scale),
            format!("OCR: {}", err.chars().take(24).collect::<String>()),
        );
    }

    // Section 1: 文字与翻译
    let ocr_label = if spec.ocr_running {
        "正在识别文字..."
    } else {
        "识别文字 (OCR)"
    };
    rb.push_action(
        "\u{E8C1}",
        spec.show_ocr_panel,
        ocr_label,
        "T",
        None,
        spec.can_ocr,
        false,
        PinMenuAction::ToggleOcrPanel,
    );
    rb.push_action(
        "\u{F2B7}",
        false,
        "AI 翻译弹窗",
        "",
        None,
        spec.can_ocr,
        false,
        PinMenuAction::AiTranslate,
    );
    let inline_badge = if spec.inline_running {
        Some(format!("{}/{}", spec.inline_done, spec.inline_total))
    } else if spec.inline_overlay {
        Some("已开启".to_string())
    } else {
        None
    };
    rb.push_action(
        "\u{E734}",
        spec.inline_overlay,
        "原位译文覆盖",
        "",
        inline_badge,
        !spec.inline_running && spec.can_ocr,
        false,
        PinMenuAction::ToggleInlineTranslate,
    );
    rb.push_sub("\u{E8A5}", "文字工具", "", SubmenuId::TextTools);
    if spec.has_note {
        rb.push_action(
            "\u{E70F}",
            false,
            "编辑便签文字",
            "双击",
            None,
            true,
            false,
            PinMenuAction::EditNote,
        );
    }

    rb.push_sep();

    // Section 2: 画面与工具
    rb.push_action(
        "\u{E7A8}",
        spec.crop_mode,
        "裁剪贴图",
        "",
        None,
        true,
        false,
        PinMenuAction::Crop,
    );
    rb.push_action(
        "\u{EF3C}",
        spec.color_pick_mode,
        "取色放大镜",
        "Alt",
        None,
        true,
        false,
        PinMenuAction::ToggleColorPick,
    );
    rb.push_sub("\u{E7AD}", "旋转与翻转", "", SubmenuId::Transform);

    rb.push_sep();

    // Section 3: 窗口显示
    rb.push_sub(
        "\u{EB42}",
        "透明度",
        format!("{}%", (spec.opacity * 100.0).round() as u32),
        SubmenuId::Opacity,
    );
    rb.push_sub(
        "\u{E9E9}",
        "缩放与显示",
        format!("{}%", (spec.scale * 100.0).round() as u32),
        SubmenuId::ScaleDisplay,
    );

    MenuSurfaceLayout {
        width,
        height: rb.y + pad_y,
        pad_x,
        pad_y,
        quick_tiles,
        quick_divider_y,
        rows: rb.rows,
    }
}

struct RowBuilder {
    width: i32,
    pad_x: i32,
    y: i32,
    row_h: i32,
    sep_h: i32,
    rows: Vec<MenuRowLayout>,
}

impl RowBuilder {
    fn new(width: i32, pad_x: i32, start_y: i32, scale: f32) -> Self {
        Self {
            width,
            pad_x,
            y: start_y,
            row_h: px(34, scale),
            sep_h: px(11, scale),
            rows: Vec::new(),
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn push_action(
        &mut self,
        icon: &'static str,
        checked: bool,
        label: impl Into<String>,
        right_hint: impl Into<String>,
        pill_badge: Option<String>,
        enabled: bool,
        danger: bool,
        action: PinMenuAction,
    ) {
        self.rows.push(MenuRowLayout {
            rect: RECT {
                left: self.pad_x,
                top: self.y,
                right: self.width - self.pad_x,
                bottom: self.y + self.row_h,
            },
            kind: RowKind::Action { action },
            icon,
            checked,
            label: label.into(),
            right_hint: right_hint.into(),
            pill_badge,
            enabled,
            danger,
        });
        self.y += self.row_h;
    }

    fn push_sub(
        &mut self,
        icon: &'static str,
        label: impl Into<String>,
        right_hint: impl Into<String>,
        submenu: SubmenuId,
    ) {
        self.rows.push(MenuRowLayout {
            rect: RECT {
                left: self.pad_x,
                top: self.y,
                right: self.width - self.pad_x,
                bottom: self.y + self.row_h,
            },
            kind: RowKind::Submenu { submenu },
            icon,
            checked: false,
            label: label.into(),
            right_hint: right_hint.into(),
            pill_badge: None,
            enabled: true,
            danger: false,
        });
        self.y += self.row_h;
    }

    fn push_sep(&mut self) {
        self.rows.push(MenuRowLayout {
            rect: RECT {
                left: self.pad_x,
                top: self.y,
                right: self.width - self.pad_x,
                bottom: self.y + self.sep_h,
            },
            kind: RowKind::Separator,
            icon: "",
            checked: false,
            label: String::new(),
            right_hint: String::new(),
            pill_badge: None,
            enabled: false,
            danger: false,
        });
        self.y += self.sep_h;
    }

    fn push_banner(&mut self, height: i32, gap_after: i32, label: String) {
        self.rows.push(MenuRowLayout {
            rect: RECT {
                left: self.pad_x,
                top: self.y,
                right: self.width - self.pad_x,
                bottom: self.y + height,
            },
            kind: RowKind::Banner,
            icon: "\u{E783}",
            checked: false,
            label,
            right_hint: String::new(),
            pill_badge: None,
            enabled: false,
            danger: true,
        });
        self.y += height + gap_after;
    }
}

fn build_submenu_layout(spec: &PinMenuSpec, id: SubmenuId, scale: f32) -> MenuSurfaceLayout {
    let width = match id {
        SubmenuId::TextTools | SubmenuId::ScaleDisplay => px(244, scale),
        SubmenuId::Transform => px(224, scale),
        SubmenuId::Opacity => px(200, scale),
    };
    let pad_x = px(8, scale);
    let pad_y = px(8, scale);
    let mut rb = RowBuilder::new(width, pad_x, pad_y, scale);

    match id {
        SubmenuId::TextTools => {
            rb.push_action(
                "\u{E8C8}",
                false,
                "复制全部文字",
                "Ctrl+Shift+C",
                None,
                spec.has_ocr,
                false,
                PinMenuAction::CopyAllText,
            );
            rb.push_action(
                "\u{E8A5}",
                false,
                "复制为排版段落",
                "",
                None,
                spec.has_ocr,
                false,
                PinMenuAction::CopyParagraphs,
            );
            rb.push_action(
                "\u{F0E2}",
                false,
                "复制为表格 (TSV)",
                "",
                None,
                spec.has_ocr,
                false,
                PinMenuAction::CopyTableTsv,
            );
            rb.push_action(
                "\u{EA18}",
                false,
                "隐私一键打码",
                "",
                None,
                spec.can_ocr,
                false,
                PinMenuAction::AutoRedact,
            );
            rb.push_sep();
            rb.push_action(
                "\u{E8B0}",
                spec.show_ocr_boxes,
                "贴图内划词 OCR",
                "",
                None,
                true,
                false,
                PinMenuAction::ToggleOcrBoxes,
            );
            rb.push_action(
                "\u{E7AD}",
                false,
                "重新 OCR 识别",
                "",
                None,
                !spec.ocr_running && spec.can_ocr,
                false,
                PinMenuAction::RerunOcr,
            );
        }
        SubmenuId::Transform => {
            rb.push_action(
                "\u{E7AD}",
                false,
                "顺时针旋转 90°",
                "R",
                None,
                true,
                false,
                PinMenuAction::Rotate90,
            );
            rb.push_action(
                "\u{E8AB}",
                false,
                "水平翻转",
                "H",
                None,
                true,
                false,
                PinMenuAction::FlipH,
            );
            rb.push_action(
                "\u{E8CB}",
                false,
                "垂直翻转",
                "V",
                None,
                true,
                false,
                PinMenuAction::FlipV,
            );
            rb.push_action(
                "\u{E790}",
                spec.beautify_enabled,
                "美化套壳 (渐变背景)",
                "",
                None,
                true,
                false,
                PinMenuAction::ToggleBeautify,
            );
            rb.push_action(
                "\u{E8F3}",
                spec.watermark_enabled,
                "自定义文字水印",
                "",
                None,
                true,
                false,
                PinMenuAction::ToggleWatermark,
            );
            rb.push_sep();
            rb.push_action(
                "\u{E7A7}",
                false,
                "重置 100% 与不透明",
                "1",
                None,
                true,
                false,
                PinMenuAction::ResetView,
            );
        }
        SubmenuId::Opacity => {
            rb.push_action(
                "\u{E8B3}",
                spec.compare_mode,
                "半透明叠图对比 (50%)",
                "D",
                None,
                true,
                false,
                PinMenuAction::ToggleCompareMode,
            );
            rb.push_sep();
            let presets = [1.0_f32, 0.8, 0.6, 0.4, 0.25];
            let labels = ["100% 不透明", "80%", "60%", "40%", "25%"];
            let best = nearest_preset_match(spec.opacity, &presets);
            for (i, (&val, &lbl)) in presets.iter().zip(labels.iter()).enumerate() {
                rb.push_action(
                    "\u{EB42}",
                    !spec.compare_mode && best == i,
                    lbl,
                    "",
                    None,
                    true,
                    false,
                    PinMenuAction::SetOpacity(val),
                );
            }
        }
        SubmenuId::ScaleDisplay => {
            let col_lbl = if spec.collapsed {
                "恢复原尺寸"
            } else {
                "收起为缩略图"
            };
            rb.push_action(
                "\u{E921}",
                spec.collapsed,
                col_lbl,
                "M",
                None,
                true,
                false,
                PinMenuAction::ToggleCollapse,
            );
            rb.push_action(
                "\u{EA80}",
                spec.click_through,
                "鼠标穿透",
                "Ctrl+Alt+X",
                None,
                true,
                false,
                PinMenuAction::ToggleClickThrough,
            );
            rb.push_sep();
            let presets = [0.5_f32, 1.0, 1.5, 2.0];
            let labels = ["50% 缩放", "100% 原始尺寸", "150% 缩放", "200% 缩放"];
            let best = nearest_preset_match(spec.scale, &presets);
            for (i, (&val, &lbl)) in presets.iter().zip(labels.iter()).enumerate() {
                rb.push_action(
                    "\u{E9E9}",
                    !spec.collapsed && best == i,
                    lbl,
                    "",
                    None,
                    true,
                    false,
                    PinMenuAction::SetScale(val),
                );
            }
        }
    }

    MenuSurfaceLayout {
        width,
        height: rb.y + pad_y,
        pad_x,
        pad_y,
        quick_tiles: Vec::new(),
        quick_divider_y: None,
        rows: rb.rows,
    }
}

fn pt_in_rect(rc: RECT, x: i32, y: i32) -> bool {
    x >= rc.left && x < rc.right && y >= rc.top && y < rc.bottom
}

fn hit_test_main(layout: &MenuSurfaceLayout, x: i32, y: i32) -> Option<HoverTarget> {
    for (i, tile) in layout.quick_tiles.iter().enumerate() {
        if pt_in_rect(tile.rect, x, y) {
            return Some(HoverTarget::Tile(i));
        }
    }
    for (i, row) in layout.rows.iter().enumerate() {
        if !matches!(row.kind, RowKind::Separator | RowKind::Banner) && pt_in_rect(row.rect, x, y) {
            return Some(HoverTarget::Row(i));
        }
    }
    None
}

fn hit_test_row(layout: &MenuSurfaceLayout, x: i32, y: i32) -> Option<usize> {
    layout.rows.iter().position(|row| {
        !matches!(row.kind, RowKind::Separator | RowKind::Banner) && pt_in_rect(row.rect, x, y)
    })
}

fn paint_menu_surface(
    hwnd: HWND,
    layout: &MenuSurfaceLayout,
    scale: f32,
    hovered_tile: Option<usize>,
    hovered_row: Option<usize>,
    active_submenu: Option<SubmenuId>,
) {
    unsafe {
        let mut ps = PAINTSTRUCT::default();
        let hdc = BeginPaint(hwnd, &mut ps);
        if hdc.is_invalid() {
            return;
        }
        let mut rc = RECT::default();
        let _ = GetClientRect(hwnd, &mut rc);
        let w = (rc.right - rc.left).max(1);
        let h = (rc.bottom - rc.top).max(1);

        let mem_dc = CreateCompatibleDC(Some(hdc));
        let mem_bmp = CreateCompatibleBitmap(hdc, w, h);
        let old_bmp = SelectObject(mem_dc, mem_bmp.into());

        // Crisp macOS / CleanShot X minimal-light surface background
        let bg_brush = CreateSolidBrush(COLORREF(0x00FF_FFFF));
        let _ = FillRect(mem_dc, &rc, bg_brush);
        let _ = DeleteObject(bg_brush.into());

        let icon_font = CreateFontW(
            -px(14, scale),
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
            w!("Segoe Fluent Icons"),
        );
        let text_font = CreateFontW(
            -px(13, scale),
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
            w!("Noto Sans SC"),
        );
        let small_font = CreateFontW(
            -px(11, scale),
            0,
            0,
            0,
            500,
            0,
            0,
            0,
            DEFAULT_CHARSET,
            OUT_DEFAULT_PRECIS,
            CLIP_DEFAULT_PRECIS,
            CLEARTYPE_QUALITY,
            DEFAULT_PITCH.0 as u32 | FF_SWISS.0 as u32,
            w!("Noto Sans SC"),
        );

        let _ = SetBkMode(mem_dc, TRANSPARENT);
        let col_text = COLORREF(0x0017_1414); // #141417
        let col_sec = COLORREF(0x005B_5252); // #52525B
        let col_muted = COLORREF(0x007A_7171); // #71717A
        let col_disabled = COLORREF(0x00AA_A1A1); // #A1A1AA
        let col_accent = COLORREF(0x00EB_6325); // #2563EB
        let col_danger = COLORREF(0x0026_26DC); // #DC2626

        let draw_round_box = |r: RECT, fill: COLORREF, border: COLORREF, radius: i32| {
            let b = CreateSolidBrush(fill);
            let p = CreatePen(PS_SOLID, 1, border);
            let old_b = SelectObject(mem_dc, b.into());
            let old_p = SelectObject(mem_dc, p.into());
            let _ = RoundRect(mem_dc, r.left, r.top, r.right, r.bottom, radius, radius);
            let _ = SelectObject(mem_dc, old_p);
            let _ = SelectObject(mem_dc, old_b);
            let _ = DeleteObject(b.into());
            let _ = DeleteObject(p.into());
        };

        let radius_tile = px(8, scale).max(5);
        let radius_row = px(7, scale).max(4);
        let radius_pill = px(11, scale).max(6);
        let radius_hint = px(5, scale).max(4);

        // Top quick-action tiles (borderless flat minimal pills)
        for (i, tile) in layout.quick_tiles.iter().enumerate() {
            let hovered = hovered_tile == Some(i);
            let fill = if tile.danger && hovered {
                COLORREF(0x00F2_F2FE) // #FEF2F2
            } else if tile.active {
                COLORREF(0x00FF_F4EF) // #EFF4FF
            } else if hovered {
                COLORREF(0x00EF_ECEA) // #EAECEF
            } else {
                COLORREF(0x00F6_F4F4) // #F4F4F6
            };
            draw_round_box(tile.rect, fill, fill, radius_tile);

            let fg = if tile.danger && hovered {
                col_danger
            } else if tile.active {
                col_accent
            } else if tile.danger {
                col_sec
            } else {
                col_text
            };

            let old_f = SelectObject(mem_dc, icon_font.into());
            let _ = SetTextColor(mem_dc, fg);
            let mut icon_rc = RECT {
                left: tile.rect.left,
                top: tile.rect.top + px(6, scale),
                right: tile.rect.right,
                bottom: tile.rect.top + px(27, scale),
            };
            let mut iw: Vec<u16> = tile.icon.encode_utf16().collect();
            let _ = DrawTextW(
                mem_dc,
                &mut iw,
                &mut icon_rc,
                DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
            );

            let _ = SelectObject(mem_dc, small_font.into());
            let mut lbl_rc = RECT {
                left: tile.rect.left,
                top: tile.rect.top + px(27, scale),
                right: tile.rect.right,
                bottom: tile.rect.bottom - px(4, scale),
            };
            let mut lw: Vec<u16> = tile.label.encode_utf16().collect();
            let _ = DrawTextW(
                mem_dc,
                &mut lw,
                &mut lbl_rc,
                DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
            );
            let _ = SelectObject(mem_dc, old_f);
        }

        if let Some(div_y) = layout.quick_divider_y {
            let div_rc = RECT {
                left: layout.pad_x + px(4, scale),
                top: div_y,
                right: layout.width - layout.pad_x - px(4, scale),
                bottom: div_y + 1,
            };
            let db = CreateSolidBrush(COLORREF(0x00F2_EEEC)); // #ECEEF2
            let _ = FillRect(mem_dc, &div_rc, db);
            let _ = DeleteObject(db.into());
        }

        // Rows
        for (i, row) in layout.rows.iter().enumerate() {
            match row.kind {
                RowKind::Separator => {
                    let sy = (row.rect.top + row.rect.bottom) / 2;
                    let sep_rc = RECT {
                        left: row.rect.left + px(10, scale),
                        top: sy,
                        right: row.rect.right - px(10, scale),
                        bottom: sy + 1,
                    };
                    let db = CreateSolidBrush(COLORREF(0x00F2_EEEC)); // #ECEEF2
                    let _ = FillRect(mem_dc, &sep_rc, db);
                    let _ = DeleteObject(db.into());
                    continue;
                }
                RowKind::Banner => {
                    draw_round_box(
                        row.rect,
                        COLORREF(0x00F2_F2FE),
                        COLORREF(0x00F2_F2FE),
                        radius_row,
                    );
                    let old_f = SelectObject(mem_dc, small_font.into());
                    let _ = SetTextColor(mem_dc, col_danger);
                    let mut trc = RECT {
                        left: row.rect.left + px(10, scale),
                        top: row.rect.top,
                        right: row.rect.right - px(8, scale),
                        bottom: row.rect.bottom,
                    };
                    let mut tw: Vec<u16> = row.label.encode_utf16().collect();
                    let _ = DrawTextW(
                        mem_dc,
                        &mut tw,
                        &mut trc,
                        DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
                    );
                    let _ = SelectObject(mem_dc, old_f);
                    continue;
                }
                _ => {}
            }

            let is_sub_open = matches!(
                row.kind,
                RowKind::Submenu { submenu } if Some(submenu) == active_submenu
            );
            let is_hovered = (hovered_row == Some(i) && row.enabled) || is_sub_open;
            if is_hovered {
                let fill = if row.danger {
                    COLORREF(0x00F2_F2FE) // #FEF2F2
                } else {
                    COLORREF(0x00F6_F4F3) // #F3F4F6
                };
                draw_round_box(row.rect, fill, fill, radius_row);
            }

            let old_f = SelectObject(mem_dc, icon_font.into());
            let icon_rect = RECT {
                left: row.rect.left + px(7, scale),
                top: row.rect.top,
                right: row.rect.left + px(31, scale),
                bottom: row.rect.bottom,
            };
            if row.checked {
                let _ = SetTextColor(
                    mem_dc,
                    if row.enabled {
                        col_accent
                    } else {
                        col_disabled
                    },
                );
                let mut chk: Vec<u16> = "\u{E73E}".encode_utf16().collect();
                let _ = DrawTextW(
                    mem_dc,
                    &mut chk,
                    &mut { icon_rect },
                    DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
                );
            } else if !row.icon.is_empty() {
                let _ = SetTextColor(
                    mem_dc,
                    if !row.enabled {
                        col_disabled
                    } else if row.danger {
                        col_danger
                    } else if is_hovered {
                        col_text
                    } else {
                        col_sec
                    },
                );
                let mut ic: Vec<u16> = row.icon.encode_utf16().collect();
                let _ = DrawTextW(
                    mem_dc,
                    &mut ic,
                    &mut { icon_rect },
                    DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
                );
            }

            let _ = SelectObject(mem_dc, text_font.into());
            let label_fg = if !row.enabled {
                col_disabled
            } else if row.danger {
                col_danger
            } else {
                col_text
            };
            let _ = SetTextColor(mem_dc, label_fg);
            let has_chevron = matches!(row.kind, RowKind::Submenu { .. });
            let right_reserve = if has_chevron {
                px(58, scale)
            } else if row.pill_badge.is_some() {
                px(64, scale)
            } else if !row.right_hint.is_empty() {
                px(92, scale)
            } else {
                px(10, scale)
            };
            let mut lbl_rc = RECT {
                left: row.rect.left + px(35, scale),
                top: row.rect.top,
                right: (row.rect.right - right_reserve).max(row.rect.left + px(40, scale)),
                bottom: row.rect.bottom,
            };
            let mut lw: Vec<u16> = row.label.encode_utf16().collect();
            let _ = DrawTextW(
                mem_dc,
                &mut lw,
                &mut lbl_rc,
                DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
            );

            if let Some(badge) = &row.pill_badge {
                let bw = px(50, scale);
                let bh = px(20, scale);
                let by = (row.rect.top + row.rect.bottom - bh) / 2;
                let brc = RECT {
                    left: row.rect.right - px(10, scale) - bw,
                    top: by,
                    right: row.rect.right - px(10, scale),
                    bottom: by + bh,
                };
                draw_round_box(
                    brc,
                    COLORREF(0x00FF_F4EF),
                    COLORREF(0x00FF_F4EF),
                    radius_pill,
                );
                let _ = SelectObject(mem_dc, small_font.into());
                let _ = SetTextColor(mem_dc, col_accent);
                let mut bw_txt: Vec<u16> = badge.encode_utf16().collect();
                let mut brc_txt = brc;
                let _ = DrawTextW(
                    mem_dc,
                    &mut bw_txt,
                    &mut brc_txt,
                    DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
                );
            } else if has_chevron {
                if !row.right_hint.is_empty() {
                    let _ = SelectObject(mem_dc, small_font.into());
                    let _ = SetTextColor(mem_dc, col_muted);
                    let mut val_rc = RECT {
                        left: row.rect.left + px(96, scale),
                        top: row.rect.top,
                        right: row.rect.right - px(25, scale),
                        bottom: row.rect.bottom,
                    };
                    let mut vw: Vec<u16> = row.right_hint.encode_utf16().collect();
                    let _ = DrawTextW(
                        mem_dc,
                        &mut vw,
                        &mut val_rc,
                        DT_RIGHT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
                    );
                }
                let _ = SelectObject(mem_dc, icon_font.into());
                let _ = SetTextColor(mem_dc, col_muted);
                let mut ch_rc = RECT {
                    left: row.rect.right - px(22, scale),
                    top: row.rect.top,
                    right: row.rect.right - px(6, scale),
                    bottom: row.rect.bottom,
                };
                let mut cw: Vec<u16> = "\u{E76C}".encode_utf16().collect();
                let _ = DrawTextW(
                    mem_dc,
                    &mut cw,
                    &mut ch_rc,
                    DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
                );
            } else if !row.right_hint.is_empty() {
                let _ = SelectObject(mem_dc, small_font.into());
                let mut measure_rc = RECT::default();
                let mut sw: Vec<u16> = row.right_hint.encode_utf16().collect();
                let _ = DrawTextW(
                    mem_dc,
                    &mut sw,
                    &mut measure_rc,
                    DT_CALCRECT | DT_SINGLELINE | DT_NOPREFIX,
                );
                let pill_w =
                    (measure_rc.right - measure_rc.left + px(12, scale)).max(px(22, scale));
                let pill_h = px(20, scale);
                let pill_y = (row.rect.top + row.rect.bottom - pill_h) / 2;
                let pill_rc = RECT {
                    left: row.rect.right - px(8, scale) - pill_w,
                    top: pill_y,
                    right: row.rect.right - px(8, scale),
                    bottom: pill_y + pill_h,
                };
                let pill_bg = if is_hovered {
                    COLORREF(0x00FF_FFFF)
                } else {
                    COLORREF(0x00F6_F4F4)
                };
                draw_round_box(pill_rc, pill_bg, pill_bg, radius_hint);
                let _ = SetTextColor(mem_dc, if row.enabled { col_muted } else { col_disabled });
                let mut draw_rc = pill_rc;
                let _ = DrawTextW(
                    mem_dc,
                    &mut sw,
                    &mut draw_rc,
                    DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
                );
            }

            let _ = SelectObject(mem_dc, old_f);
        }

        let _ = BitBlt(hdc, 0, 0, w, h, Some(mem_dc), 0, 0, SRCCOPY);
        let _ = SelectObject(mem_dc, old_bmp);
        let _ = DeleteObject(mem_bmp.into());
        let _ = DeleteDC(mem_dc);
        let _ = DeleteObject(icon_font.into());
        let _ = DeleteObject(text_font.into());
        let _ = DeleteObject(small_font.into());
        let _ = EndPaint(hwnd, &ps);
    }
}

unsafe fn close_open_submenu(state: &mut MainMenuState) {
    if let Some((_, sub_hwnd)) = state.open_submenu.take() {
        if IsWindow(Some(sub_hwnd)).as_bool() {
            let _ = DestroyWindow(sub_hwnd);
        }
    }
}

unsafe fn open_submenu_for_row(
    main_hwnd: HWND,
    state: &mut MainMenuState,
    sub_id: SubmenuId,
    row_rect: RECT,
) {
    if let Some((cur_id, cur_hwnd)) = state.open_submenu {
        if cur_id == sub_id && IsWindow(Some(cur_hwnd)).as_bool() {
            return;
        }
    }
    close_open_submenu(state);

    let Ok(hmod) = GetModuleHandleW(None) else {
        return;
    };
    let sub_layout = build_submenu_layout(&state.spec, sub_id, state.scale);
    let mut main_rc = RECT::default();
    if GetWindowRect(main_hwnd, &mut main_rc).is_err() {
        return;
    }
    let work = monitor_work_area_at(POINT {
        x: main_rc.left,
        y: main_rc.top,
    });
    let (sx, sy) = submenu_origin_for_parent_row(
        main_rc,
        row_rect,
        sub_layout.width,
        sub_layout.height,
        sub_layout.pad_y,
        work,
    );
    let sub_w = sub_layout.width;
    let sub_h = sub_layout.height;

    let Ok(sub_hwnd) = CreateWindowExW(
        WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
        SUB_MENU_CLASS,
        w!(""),
        WS_POPUP | WS_CLIPCHILDREN,
        sx,
        sy,
        sub_w,
        sub_h,
        Some(main_hwnd),
        None,
        Some(hmod.into()),
        None,
    ) else {
        return;
    };

    let sub_state = Box::new(SubMenuState {
        main_hwnd,
        scale: state.scale,
        layout: sub_layout,
        hovered_row: None,
        tx: state.tx.clone(),
        ctx_repaint: state.ctx_repaint.clone(),
    });
    SetWindowLongPtrW(sub_hwnd, GWLP_USERDATA, Box::into_raw(sub_state) as isize);
    apply_win11_menu_chrome(sub_hwnd);
    let _ = SetWindowPos(
        sub_hwnd,
        Some(HWND_TOPMOST),
        sx,
        sy,
        sub_w,
        sub_h,
        SWP_NOACTIVATE | SWP_SHOWWINDOW,
    );
    let _ = SetTimer(Some(sub_hwnd), 1, 45, None);
    state.open_submenu = Some((sub_id, sub_hwnd));
}

unsafe extern "system" fn main_menu_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut MainMenuState;

    match msg {
        WM_ERASEBKGND => LRESULT(1),
        WM_SETCURSOR => {
            if let Ok(cur) = LoadCursorW(None, IDC_ARROW) {
                let _ = SetCursor(Some(cur));
            }
            LRESULT(1)
        }
        WM_PAINT => {
            if !ptr.is_null() {
                let state = &*ptr;
                let h_tile = match state.hovered {
                    Some(HoverTarget::Tile(i)) => Some(i),
                    _ => None,
                };
                let h_row = match state.hovered {
                    Some(HoverTarget::Row(i)) => Some(i),
                    _ => None,
                };
                let sub_id = state.open_submenu.map(|(id, _)| id);
                paint_menu_surface(hwnd, &state.layout, state.scale, h_tile, h_row, sub_id);
                return LRESULT(0);
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        WM_MOUSEMOVE => {
            if !ptr.is_null() {
                let state = &mut *ptr;
                let x = (lparam.0 & 0xFFFF) as i16 as i32;
                let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
                let next = hit_test_main(&state.layout, x, y);
                if next != state.hovered {
                    state.hovered = next;
                    match next {
                        Some(HoverTarget::Row(i)) => {
                            if let Some(row) = state.layout.rows.get(i).cloned() {
                                match row.kind {
                                    RowKind::Submenu { submenu } => {
                                        open_submenu_for_row(hwnd, state, submenu, row.rect);
                                    }
                                    _ => close_open_submenu(state),
                                }
                            }
                        }
                        Some(HoverTarget::Tile(_)) | None => {
                            close_open_submenu(state);
                        }
                    }
                    let _ = InvalidateRect(Some(hwnd), None, false);
                }
            }
            LRESULT(0)
        }
        WM_TIMER => {
            if !ptr.is_null() {
                let state = &mut *ptr;
                let mut pt = POINT::default();
                if GetCursorPos(&mut pt).is_ok() && ScreenToClient(hwnd, &mut pt).as_bool() {
                    let mut rc = RECT::default();
                    let _ = GetClientRect(hwnd, &mut rc);
                    let next =
                        if pt_in_rect(rc, pt.x, pt.y) {
                            hit_test_main(&state.layout, pt.x, pt.y)
                        } else if state.open_submenu.is_some() {
                            match state.hovered {
                                Some(HoverTarget::Row(i))
                                    if state.layout.rows.get(i).is_some_and(|r| {
                                        matches!(r.kind, RowKind::Submenu { .. })
                                    }) =>
                                {
                                    state.hovered
                                }
                                _ => None,
                            }
                        } else {
                            None
                        };
                    if next != state.hovered {
                        state.hovered = next;
                        let _ = InvalidateRect(Some(hwnd), None, false);
                    }
                }
            }
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            if !ptr.is_null() {
                let state = &mut *ptr;
                let x = (lparam.0 & 0xFFFF) as i16 as i32;
                let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
                match hit_test_main(&state.layout, x, y) {
                    Some(HoverTarget::Tile(i)) => {
                        if let Some(tile) = state.layout.quick_tiles.get(i) {
                            let action = tile.action.clone();
                            state.dispatched = true;
                            let _ = state.tx.send(action);
                            state.ctx_repaint.request_repaint();
                            close_open_submenu(state);
                            let _ = DestroyWindow(hwnd);
                        }
                    }
                    Some(HoverTarget::Row(i)) => {
                        if let Some(row) = state.layout.rows.get(i).cloned() {
                            match row.kind {
                                RowKind::Action { action } if row.enabled => {
                                    state.dispatched = true;
                                    let _ = state.tx.send(action);
                                    state.ctx_repaint.request_repaint();
                                    close_open_submenu(state);
                                    let _ = DestroyWindow(hwnd);
                                }
                                RowKind::Submenu { submenu } => {
                                    open_submenu_for_row(hwnd, state, submenu, row.rect);
                                    let _ = InvalidateRect(Some(hwnd), None, false);
                                }
                                _ => {}
                            }
                        }
                    }
                    None => {
                        close_open_submenu(state);
                        let _ = DestroyWindow(hwnd);
                    }
                }
                return LRESULT(0);
            }
            let _ = DestroyWindow(hwnd);
            LRESULT(0)
        }
        WM_RBUTTONUP => {
            let _ = DestroyWindow(hwnd);
            LRESULT(0)
        }
        WM_KEYDOWN => {
            if wparam.0 == VK_ESCAPE.0 as usize {
                let _ = DestroyWindow(hwnd);
            }
            LRESULT(0)
        }
        WM_ACTIVATE => {
            if (wparam.0 & 0xFFFF) == 0 {
                let _ = DestroyWindow(hwnd);
            }
            LRESULT(0)
        }
        WM_KILLFOCUS => {
            let _ = DestroyWindow(hwnd);
            LRESULT(0)
        }
        WM_CLOSE => {
            let _ = DestroyWindow(hwnd);
            LRESULT(0)
        }
        WM_NCDESTROY => {
            let _ = KillTimer(Some(hwnd), 1);
            let _ = ACTIVE_PIN_MENU_HWND.compare_exchange(
                hwnd.0 as isize,
                0,
                Ordering::AcqRel,
                Ordering::Relaxed,
            );
            if !ptr.is_null() {
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
                let mut state = Box::from_raw(ptr);
                close_open_submenu(&mut state);
                state.open_flag.store(false, Ordering::Release);
                state.ctx_repaint.request_repaint();
                drop(state);
            }
            PostQuitMessage(0);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

unsafe extern "system" fn sub_menu_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut SubMenuState;

    match msg {
        WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
        WM_ERASEBKGND => LRESULT(1),
        WM_SETCURSOR => {
            if let Ok(cur) = LoadCursorW(None, IDC_ARROW) {
                let _ = SetCursor(Some(cur));
            }
            LRESULT(1)
        }
        WM_PAINT => {
            if !ptr.is_null() {
                let state = &*ptr;
                paint_menu_surface(
                    hwnd,
                    &state.layout,
                    state.scale,
                    None,
                    state.hovered_row,
                    None,
                );
                return LRESULT(0);
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        WM_MOUSEMOVE => {
            if !ptr.is_null() {
                let state = &mut *ptr;
                let x = (lparam.0 & 0xFFFF) as i16 as i32;
                let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
                let next = hit_test_row(&state.layout, x, y);
                if next != state.hovered_row {
                    state.hovered_row = next;
                    let _ = InvalidateRect(Some(hwnd), None, false);
                }
            }
            LRESULT(0)
        }
        WM_TIMER => {
            if !ptr.is_null() {
                let state = &mut *ptr;
                let mut pt = POINT::default();
                if GetCursorPos(&mut pt).is_ok() && ScreenToClient(hwnd, &mut pt).as_bool() {
                    let mut rc = RECT::default();
                    let _ = GetClientRect(hwnd, &mut rc);
                    let next = if pt_in_rect(rc, pt.x, pt.y) {
                        hit_test_row(&state.layout, pt.x, pt.y)
                    } else {
                        None
                    };
                    if next != state.hovered_row {
                        state.hovered_row = next;
                        let _ = InvalidateRect(Some(hwnd), None, false);
                    }
                }
            }
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            if !ptr.is_null() {
                let state = &*ptr;
                let x = (lparam.0 & 0xFFFF) as i16 as i32;
                let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
                if let Some(idx) = hit_test_row(&state.layout, x, y) {
                    if let Some(row) = state.layout.rows.get(idx) {
                        if let RowKind::Action { action } = &row.kind {
                            if row.enabled {
                                let main_hwnd = state.main_hwnd;
                                let _ = state.tx.send(action.clone());
                                state.ctx_repaint.request_repaint();
                                let _ = DestroyWindow(hwnd);
                                if IsWindow(Some(main_hwnd)).as_bool() {
                                    let _ = PostMessageW(
                                        Some(main_hwnd),
                                        WM_CLOSE,
                                        WPARAM(0),
                                        LPARAM(0),
                                    );
                                }
                            }
                        }
                    }
                }
            }
            LRESULT(0)
        }
        WM_NCDESTROY => {
            let _ = KillTimer(Some(hwnd), 1);
            if !ptr.is_null() {
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
                drop(Box::from_raw(ptr));
            }
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

fn run_pin_menu_thread(
    anchor_px: (i32, i32),
    spec: PinMenuSpec,
    open_flag: Arc<AtomicBool>,
    tx: Sender<PinMenuAction>,
    ctx_repaint: egui::Context,
) {
    ensure_window_classes();

    unsafe {
        let Ok(hmod) = GetModuleHandleW(None) else {
            open_flag.store(false, Ordering::Release);
            return;
        };
        let Ok(hwnd) = CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_TOOLWINDOW,
            MAIN_MENU_CLASS,
            w!(""),
            WS_POPUP | WS_CLIPCHILDREN,
            anchor_px.0,
            anchor_px.1,
            1,
            1,
            None,
            None,
            Some(hmod.into()),
            None,
        ) else {
            open_flag.store(false, Ordering::Release);
            return;
        };

        let dpi = GetDpiForWindow(hwnd);
        let scale = if dpi >= 96 { dpi as f32 / 96.0 } else { 1.0 };
        let layout = build_main_menu_layout(&spec, scale);
        let work = monitor_work_area_at(POINT {
            x: anchor_px.0,
            y: anchor_px.1,
        });
        let (x, y) = clamp_popup_origin(anchor_px, layout.width, layout.height, work);
        let w = layout.width;
        let h = layout.height;

        let state = Box::new(MainMenuState {
            spec,
            scale,
            layout,
            hovered: None,
            open_submenu: None,
            tx,
            ctx_repaint: ctx_repaint.clone(),
            open_flag: Arc::clone(&open_flag),
            dispatched: false,
        });
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, Box::into_raw(state) as isize);
        ACTIVE_PIN_MENU_HWND.store(hwnd.0 as isize, Ordering::Release);
        apply_win11_menu_chrome(hwnd);

        let _ = SetWindowPos(hwnd, Some(HWND_TOPMOST), x, y, w, h, SWP_SHOWWINDOW);
        let _ = SetForegroundWindow(hwnd);
        let _ = SetTimer(Some(hwnd), 1, 45, None);

        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        open_flag.store(false, Ordering::Release);
        ctx_repaint.request_repaint();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_spec() -> PinMenuSpec {
        PinMenuSpec {
            has_ocr: true,
            ocr_running: false,
            can_ocr: true,
            show_ocr_panel: false,
            ocr_error: None,
            inline_overlay: true,
            inline_running: false,
            inline_done: 2,
            inline_total: 2,
            show_ocr_boxes: false,
            has_note: false,
            annotating: false,
            crop_mode: false,
            color_pick_mode: false,
            beautify_enabled: false,
            watermark_enabled: false,
            compare_mode: false,
            always_on_top: true,
            collapsed: false,
            click_through: false,
            opacity: 0.8,
            scale: 1.0,
        }
    }

    #[test]
    fn builds_compact_fluent_main_menu_and_hit_tests() {
        let spec = sample_spec();
        let layout = build_main_menu_layout(&spec, 1.0);
        assert_eq!(layout.quick_tiles.len(), 5);
        assert!(layout.height < 420);
        assert_eq!(layout.quick_tiles[0].label, "复制");
        assert!(layout.quick_tiles[3].active);
        assert!(layout.quick_tiles[4].danger);

        let tile0_center = (
            (layout.quick_tiles[0].rect.left + layout.quick_tiles[0].rect.right) / 2,
            (layout.quick_tiles[0].rect.top + layout.quick_tiles[0].rect.bottom) / 2,
        );
        assert_eq!(
            hit_test_main(&layout, tile0_center.0, tile0_center.1),
            Some(HoverTarget::Tile(0))
        );

        let inline_row = layout
            .rows
            .iter()
            .find(|r| r.label == "原位译文覆盖")
            .expect("inline translation row");
        assert!(inline_row.checked);
        assert_eq!(inline_row.pill_badge.as_deref(), Some("已开启"));

        let op_sub = build_submenu_layout(&spec, SubmenuId::Opacity, 1.0);
        assert_eq!(op_sub.rows.len(), 7); // Compare toggle + Separator + 5 presets
        assert!(op_sub.rows[3].checked); // 80% matches spec.opacity = 0.8
    }

    #[test]
    fn clamps_popup_and_flips_submenu_near_screen_edges() {
        let work = RECT {
            left: 0,
            top: 0,
            right: 1920,
            bottom: 1040,
        };
        let (cx, cy) = clamp_popup_origin((1900, 1000), 256, 360, work);
        assert!(cx + 256 <= work.right - 4);
        assert!(cy + 360 <= work.bottom - 4);

        let main_rc = RECT {
            left: 1650,
            top: 300,
            right: 1906,
            bottom: 660,
        };
        let row_rc = RECT {
            left: 6,
            top: 200,
            right: 250,
            bottom: 232,
        };
        let (sx, sy) = submenu_origin_for_parent_row(main_rc, row_rc, 228, 180, 6, work);
        assert!(sx + 228 <= main_rc.left); // flipped left cleanly
        assert!(sy >= work.top + 4);
    }
}
