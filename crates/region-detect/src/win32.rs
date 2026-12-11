use std::ffi::c_void;
use std::mem::size_of;
use std::path::Path;
use std::sync::{mpsc, Mutex};
use std::time::Instant;

use capture::{enumerate_monitors, Point, Rect, VirtualDesktop};
use windows::core::{BOOL, PWSTR};
use windows::Win32::Foundation::{CloseHandle, HWND, LPARAM, MAX_PATH, POINT, RECT};
use windows::Win32::Graphics::Dwm::{
    DwmGetWindowAttribute, DWMWA_CLOAKED, DWMWA_EXTENDED_FRAME_BOUNDS,
};
use windows::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MonitorFromWindow, ScreenToClient, MONITORINFO, MONITOR_DEFAULTTONEAREST,
};
use windows::Win32::System::Threading::{
    GetCurrentProcessId, OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32,
    PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows::Win32::UI::WindowsAndMessaging::{
    ChildWindowFromPointEx, EnumWindows, GetClassNameW, GetLayeredWindowAttributes, GetWindowLongW,
    GetWindowRect, GetWindowTextW, GetWindowThreadProcessId, IsHungAppWindow, IsIconic,
    IsWindowVisible, IsZoomed, CWP_SKIPINVISIBLE, CWP_SKIPTRANSPARENT, GWL_EXSTYLE, GWL_STYLE,
    LWA_ALPHA, WS_CAPTION, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TRANSPARENT,
    WS_POPUP, WS_THICKFRAME,
};

use crate::occlusion::is_fully_covered;
use crate::uia::{collect_popup_msaa_rects, is_hwnd_responsive, shared_uia_worker, UiaQueryResult};
use crate::{DetectedRegion, RegionDetector};

const SNAPSHOT_BUDGET_MS: u128 = 250;
const POPUP_MSAA_BUDGET_MS: i128 = 160;
const MIN_REGION_SIZE: i32 = 8;
const MIN_CHILD_REGION_SIZE: i32 = 20;

const CLASS_BLACKLIST: &[&str] = &[
    "Progman",
    "WorkerW",
    "tooltips_class32",
    "IME",
    "MSCTFIME UI",
    "DummyDWMListenerWindow",
    "ApplicationFrameInputSinkWindow",
    "EdgeUiInputTopWndClass",
    "EdgeUiInputWndClass",
    "Winit Thread Event Target",
    "FlashPinTrayWindowClass",
    "FlashPinTrayMenuClass",
    "FlashPinDesktopToastClass",
    "ForegroundStaging",
    "Shell_InputSwitchTopLevelWindow",
    "Windows.UI.Core.CoreWindow",
    "Windows.UI.Composition.DesktopWindowContentBridge",
    "Windows.Internal.Shell.TabProxyWindow",
    "CEF-OSC-WIDGET",
    "NarratorHelperWindow",
    "Xaml_WindowedPopupClass",
    "PopupHost",
    "Shell_Dim",
    "PseudoConsoleWindow",
    "Shell_LightDismissOverlay",
    "XamlExplorerHostIslandWindow",
    "TopLevelWindowForOverflowXamlIsland",
    "Windows.UI.Input.InputSite.WindowClass",
    "CiceroUIWndFrame",
    "SysShadow",
    "TaskListThumbnailWnd",
    "MultitaskingViewFrame",
    "ApplicationManager_ImmersiveShellWindow",
    "ApplicationManager_DesktopShellWindow",
    "Chrome_SystemMessageWindow",
    "Chrome_WidgetWin_0",
    "Internet Explorer_Hidden",
    "WeChatShadowWnd",
    "ShadowWindow",
];

/// Entry in a top-to-bottom Z-order desktop window snapshot.
#[derive(Debug, Clone)]
pub struct WindowEntry {
    pub hwnd_raw: isize,
    pub class_name: String,
    pub ex_style: u32,
    pub region: DetectedRegion,
    pub children: Vec<Rect>,
}

/// Clean-room Win32 Z-order + DWM bounds + occlusion + cached UIA spatial descent
/// + scoped inline popup MSAA + live `ChildWindowFromPointEx` region detector.
#[derive(Debug)]
pub struct Win32RegionDetector {
    monitors: Vec<Rect>,
    windows: Vec<WindowEntry>,
    current_stack: Vec<Rect>,
    stack_index: usize,
    uia_tx: mpsc::Sender<UiaQueryResult>,
    uia_rx: Mutex<mpsc::Receiver<UiaQueryResult>>,
    uia_seq: u64,
    in_flight_seq: u64,
    last_submit_hwnd: isize,
    last_submit_pt: Option<Point>,
    last_submit_at: Option<Instant>,
    last_resolved_hwnd: isize,
    last_resolved_stack: Vec<Rect>,
}

impl Default for Win32RegionDetector {
    fn default() -> Self {
        let (uia_tx, uia_rx) = mpsc::channel();
        Self {
            monitors: Vec::new(),
            windows: Vec::new(),
            current_stack: Vec::new(),
            stack_index: 0,
            uia_tx,
            uia_rx: Mutex::new(uia_rx),
            uia_seq: 0,
            in_flight_seq: 0,
            last_submit_hwnd: 0,
            last_submit_pt: None,
            last_submit_at: None,
            last_resolved_hwnd: 0,
            last_resolved_stack: Vec::new(),
        }
    }
}

impl Win32RegionDetector {
    pub fn new() -> Self {
        Self::default()
    }

    /// Constructs a detector from pre-built synthetic windows (used for deterministic tests).
    pub fn from_synthetic(monitors: Vec<Rect>, entries: Vec<(DetectedRegion, Vec<Rect>)>) -> Self {
        let windows = entries
            .into_iter()
            .map(|(region, mut children)| {
                children.sort_by_key(|r| (r.width as i64) * (r.height as i64));
                WindowEntry {
                    hwnd_raw: 0,
                    class_name: String::new(),
                    ex_style: 0,
                    region,
                    children,
                }
            })
            .collect();
        let mut det = Self::new();
        det.monitors = monitors;
        det.windows = windows;
        det
    }

    /// Returns the captured top-level visible windows in front-to-back Z-order.
    pub fn window_entries(&self) -> &[WindowEntry] {
        &self.windows
    }

    fn drain_uia_results(&mut self) -> Option<UiaQueryResult> {
        let mut latest = None;
        let rx = self.uia_rx.lock().ok()?;
        while let Ok(res) = rx.try_recv() {
            if res.seq >= self.in_flight_seq {
                self.in_flight_seq = 0;
            }
            latest = Some(res);
        }
        latest
    }

    fn maybe_submit_uia(&mut self, hwnd_raw: isize, window_rect: Rect, point: Point, force: bool) {
        if hwnd_raw == 0 {
            return;
        }
        // Skip re-querying if we already resolved a tight leaf control under the cursor.
        if !force
            && hwnd_raw == self.last_resolved_hwnd
            && self.last_resolved_stack.first().is_some_and(|&r0| {
                rect_contains_point(r0, point) && r0.width <= 120 && r0.height <= 120
            })
        {
            return;
        }

        if self.in_flight_seq != 0 && self.last_submit_hwnd == hwnd_raw {
            let elapsed_ok = self
                .last_submit_at
                .is_some_and(|t| t.elapsed().as_millis() >= 25);
            let moved_enough = self
                .last_submit_pt
                .is_some_and(|p| (p.x - point.x).abs() >= 6 || (p.y - point.y).abs() >= 6);
            if !elapsed_ok || !moved_enough {
                return;
            }
        }

        self.uia_seq = self.uia_seq.saturating_add(1);
        let seq = self.uia_seq;
        if shared_uia_worker().submit_point_in_window(
            seq,
            hwnd_raw,
            window_rect,
            point,
            90,
            self.uia_tx.clone(),
        ) {
            self.in_flight_seq = seq;
            self.last_submit_hwnd = hwnd_raw;
            self.last_submit_pt = Some(point);
            self.last_submit_at = Some(Instant::now());
        }
    }

    fn build_hierarchy_at(&mut self, point: Point) -> Option<DetectedRegion> {
        self.current_stack.clear();
        self.stack_index = 0;
        let drained = self.drain_uia_results();

        let monitor_rect = self
            .monitors
            .iter()
            .copied()
            .find(|m| rect_contains_point(*m, point));

        if let Some(entry_idx) = self
            .windows
            .iter()
            .position(|w| rect_contains_point(w.region.rect, point))
        {
            let hwnd_raw = self.windows[entry_idx].hwnd_raw;
            let window_rect = self.windows[entry_idx].region.rect;
            let class_name = self.windows[entry_idx].class_name.clone();
            let title = self.windows[entry_idx].region.title.clone();
            let process_name = self.windows[entry_idx].region.process_name.clone();
            let static_children = self.windows[entry_idx].children.clone();

            if let Some(res) = drained {
                if res.hwnd_raw == hwnd_raw {
                    self.last_resolved_hwnd = res.hwnd_raw;
                    self.last_resolved_stack = res.rects;
                }
            }

            if self.last_resolved_hwnd != hwnd_raw {
                self.last_resolved_hwnd = 0;
                self.last_resolved_stack.clear();
            }

            let mut stack: Vec<Rect> = Vec::new();
            for child in static_children {
                if rect_contains_point(child, point)
                    && child != window_rect
                    && !stack.contains(&child)
                {
                    stack.push(child);
                }
            }

            if hwnd_raw != 0 {
                let live_children = unsafe {
                    drill_win32_child_chain(
                        HWND(hwnd_raw as *mut c_void),
                        window_rect,
                        &class_name,
                        point,
                    )
                };
                for r in live_children {
                    if rect_contains_point(r, point) && r != window_rect && !stack.contains(&r) {
                        stack.push(r);
                    }
                }
            }

            // Retain matching UIA rects from the prior frame or freshly drained worker output
            // inside the same window to avoid dropping completed refinements on minor moves.
            if hwnd_raw == self.last_resolved_hwnd
                && (hwnd_raw != 0 || !self.last_resolved_stack.is_empty())
            {
                for &r in &self.last_resolved_stack {
                    if rect_contains_point(r, point) && r != window_rect && !stack.contains(&r) {
                        stack.push(r);
                    }
                }
            }

            stack.sort_by_key(|r| (r.width as i64) * (r.height as i64));
            if !stack.contains(&window_rect) {
                stack.push(window_rect);
            }
            if let Some(mon) = monitor_rect {
                if !stack.contains(&mon) {
                    stack.push(mon);
                }
            }

            self.current_stack = stack;
            self.stack_index = choose_default_stack_index(&self.current_stack, window_rect);
            self.maybe_submit_uia(hwnd_raw, window_rect, point, false);

            let top_rect = *self.current_stack.get(self.stack_index)?;
            return Some(DetectedRegion {
                rect: top_rect,
                title,
                process_name,
            });
        }

        self.last_resolved_hwnd = 0;
        self.last_resolved_stack.clear();

        if let Some(mon) = monitor_rect {
            self.current_stack.push(mon);
            return Some(DetectedRegion {
                rect: mon,
                title: "Display".to_string(),
                process_name: String::new(),
            });
        }

        None
    }
}

impl RegionDetector for Win32RegionDetector {
    fn snapshot_desktop(&mut self) {
        self.windows.clear();
        self.current_stack.clear();
        self.stack_index = 0;
        self.in_flight_seq = 0;
        self.last_submit_hwnd = 0;
        self.last_submit_pt = None;
        self.last_submit_at = None;
        self.last_resolved_hwnd = 0;
        self.last_resolved_stack.clear();
        if let Ok(rx) = self.uia_rx.lock() {
            while rx.try_recv().is_ok() {}
        }

        let monitors_info = enumerate_monitors().unwrap_or_default();
        let desktop = VirtualDesktop::from_monitors(monitors_info.clone());
        self.monitors = monitors_info.into_iter().map(|m| m.rect).collect();
        let Some(desktop_rect) = desktop.whole_rect() else {
            return;
        };

        let own_pid = unsafe { GetCurrentProcessId() };
        let mut state = EnumState {
            own_pid,
            desktop_rect,
            monitors: &self.monitors,
            start: Instant::now(),
            popup_msaa_budget_ms_left: POPUP_MSAA_BUDGET_MS,
            occluders: Vec::new(),
            entries: Vec::new(),
        };

        unsafe {
            let lparam = LPARAM((&mut state as *mut EnumState<'_>) as isize);
            let _ = EnumWindows(Some(enum_window_proc), lparam);
        }

        self.windows = state.entries;
    }

    fn detect_at(&mut self, point: Point) -> Option<DetectedRegion> {
        self.build_hierarchy_at(point)
    }

    fn poll_refinement(&mut self, point: Point) -> Option<DetectedRegion> {
        let res = self.drain_uia_results()?;

        let entry_idx = self
            .windows
            .iter()
            .position(|w| rect_contains_point(w.region.rect, point))?;
        let entry = &self.windows[entry_idx];
        if entry.hwnd_raw != res.hwnd_raw {
            return None;
        }

        let window_rect = entry.region.rect;
        let title = entry.region.title.clone();
        let process_name = entry.region.process_name.clone();
        let class_name = entry.class_name.clone();
        let static_children = entry.children.clone();

        self.last_resolved_hwnd = res.hwnd_raw;
        self.last_resolved_stack = res.rects.clone();

        let mut combined: Vec<Rect> = Vec::new();
        for r in &res.rects {
            if rect_contains_point(*r, point) && *r != window_rect && !combined.contains(r) {
                combined.push(*r);
            }
        }
        for child in static_children {
            if rect_contains_point(child, point)
                && child != window_rect
                && !combined.contains(&child)
            {
                combined.push(child);
            }
        }
        let live_children = unsafe {
            drill_win32_child_chain(
                HWND(res.hwnd_raw as *mut c_void),
                window_rect,
                &class_name,
                point,
            )
        };
        for r in live_children {
            if rect_contains_point(r, point) && r != window_rect && !combined.contains(&r) {
                combined.push(r);
            }
        }

        // If the cursor swept away while UIA ran and nothing matched `point`, request one follow-up query.
        if combined.is_empty()
            && !res.rects.is_empty()
            && ((point.x - res.point.x).abs() > 4 || (point.y - res.point.y).abs() > 4)
            && self.in_flight_seq == 0
        {
            self.maybe_submit_uia(res.hwnd_raw, window_rect, point, true);
        }

        combined.sort_by_key(|r| (r.width as i64) * (r.height as i64));
        if !combined.contains(&window_rect) {
            combined.push(window_rect);
        }
        if let Some(mon) = self
            .monitors
            .iter()
            .copied()
            .find(|m| rect_contains_point(*m, point))
        {
            if !combined.contains(&mon) {
                combined.push(mon);
            }
        }

        self.current_stack = combined;
        self.stack_index = choose_default_stack_index(&self.current_stack, window_rect);
        let top_rect = *self.current_stack.get(self.stack_index)?;
        Some(DetectedRegion {
            rect: top_rect,
            title,
            process_name,
        })
    }

    fn has_pending_refinement(&self) -> bool {
        self.in_flight_seq != 0
    }

    fn step_parent(&mut self) -> Option<Rect> {
        if self.current_stack.is_empty() {
            return None;
        }
        if self.stack_index + 1 < self.current_stack.len() {
            self.stack_index += 1;
        }
        self.current_stack.get(self.stack_index).copied()
    }

    fn step_child(&mut self, point: Point) -> Option<Rect> {
        if self.current_stack.is_empty() {
            self.build_hierarchy_at(point)?;
        }
        if self.stack_index > 0 {
            self.stack_index -= 1;
        }
        self.current_stack.get(self.stack_index).copied()
    }
}

/// Picks a calm, structural container as the default hover target instead of jumping into tiny
/// leaf controls: selects the smallest panel/dialog (`>= 240x180`, meaningful share of window area),
/// or falls back to the window itself. Scroll wheel down still drills into finer controls.
fn choose_default_stack_index(stack: &[Rect], window_rect: Rect) -> usize {
    if stack.is_empty() {
        return 0;
    }
    let win_idx = stack.iter().position(|&r| r == window_rect).unwrap_or(0);
    let window_area = (window_rect.width.max(1) as i64) * (window_rect.height.max(1) as i64);
    let min_area = (window_area / 20).max(45_000);
    let max_area = window_area * 92 / 100;

    for (idx, r) in stack[..win_idx].iter().enumerate() {
        let area = (r.width as i64) * (r.height as i64);
        if r.width >= 240 && r.height >= 180 && area >= min_area && area < max_area {
            return idx;
        }
    }
    win_idx
}

struct EnumState<'a> {
    own_pid: u32,
    desktop_rect: Rect,
    monitors: &'a [Rect],
    start: Instant,
    popup_msaa_budget_ms_left: i128,
    occluders: Vec<Rect>,
    entries: Vec<WindowEntry>,
}

unsafe extern "system" fn enum_window_proc(hwnd: HWND, lparam: LPARAM) -> BOOL {
    let state = &mut *(lparam.0 as *mut EnumState<'_>);
    if state.start.elapsed().as_millis() > SNAPSHOT_BUDGET_MS {
        return BOOL(0);
    }

    if !IsWindowVisible(hwnd).as_bool() || IsIconic(hwnd).as_bool() {
        return BOOL(1);
    }

    let mut pid: u32 = 0;
    let _ = GetWindowThreadProcessId(hwnd, Some(&mut pid));
    if pid == state.own_pid {
        return BOOL(1);
    }

    let style = GetWindowLongW(hwnd, GWL_STYLE) as u32;
    let ex_style = GetWindowLongW(hwnd, GWL_EXSTYLE) as u32;
    if (ex_style & WS_EX_TRANSPARENT.0) != 0 {
        return BOOL(1);
    }

    let mut cloaked: u32 = 0;
    if DwmGetWindowAttribute(
        hwnd,
        DWMWA_CLOAKED,
        (&mut cloaked as *mut u32).cast::<c_void>(),
        size_of::<u32>() as u32,
    )
    .is_ok()
        && cloaked != 0
    {
        return BOOL(1);
    }

    let class_name = read_class_name(hwnd);
    if CLASS_BLACKLIST
        .iter()
        .any(|blocked| blocked.eq_ignore_ascii_case(&class_name))
    {
        return BOOL(1);
    }

    if IsHungAppWindow(hwnd).as_bool() {
        return BOOL(1);
    }

    let Some(raw_rect) = read_window_bounds(hwnd) else {
        return BOOL(1);
    };
    let Some(rect) = raw_rect.intersect(state.desktop_rect) else {
        return BOOL(1);
    };
    if rect.width < MIN_REGION_SIZE || rect.height < MIN_REGION_SIZE {
        return BOOL(1);
    }

    let title = read_window_title(hwnd);
    if title == "flashpin snip" || title == "flashpin snip host" {
        return BOOL(1);
    }

    let is_popup = is_transient_popup_menu(style, &class_name, rect, state.desktop_rect);
    if should_skip_ghost_window(
        &title,
        &class_name,
        style,
        ex_style,
        rect,
        state.desktop_rect,
        state.monitors,
        is_popup,
    ) {
        return BOOL(1);
    }

    if (ex_style & WS_EX_LAYERED.0) != 0 {
        let mut alpha: u8 = 255;
        let mut flags = windows::Win32::UI::WindowsAndMessaging::LAYERED_WINDOW_ATTRIBUTES_FLAGS(0);
        match GetLayeredWindowAttributes(hwnd, None, Some(&mut alpha), Some(&mut flags)) {
            Ok(()) => {
                if flags.contains(LWA_ALPHA) && alpha < 15 {
                    return BOOL(1);
                }
            }
            Err(_) => {
                // `UpdateLayeredWindow` per-pixel alpha windows (HUDs, shadows, transparent overlays):
                // never treat untitled or tool/no-activate non-menu overlays as selectable windows.
                if !is_popup
                    && (title.is_empty()
                        || (ex_style & (WS_EX_NOACTIVATE.0 | WS_EX_TOOLWINDOW.0)) != 0)
                {
                    return BOOL(1);
                }
            }
        }
    }

    if is_fully_covered(rect, &state.occluders) {
        return BOOL(1);
    }

    let process_name = read_process_basename(pid);
    let mut children = Vec::new();
    if is_popup && state.popup_msaa_budget_ms_left > 0 && is_hwnd_responsive(hwnd, 25) {
        let t0 = Instant::now();
        children = collect_popup_msaa_rects(hwnd, rect, 40);
        let used = t0.elapsed().as_millis() as i128;
        state.popup_msaa_budget_ms_left -= used.max(1);
    }

    if !is_popup && should_window_occlude(false, ex_style, &class_name) {
        state.occluders.push(rect);
    }

    state.entries.push(WindowEntry {
        hwnd_raw: hwnd.0 as isize,
        class_name,
        ex_style,
        region: DetectedRegion {
            rect,
            title,
            process_name,
        },
        children,
    });

    BOOL(1)
}

fn covers_bounds_approx(rect: Rect, bounds: Rect) -> bool {
    bounds.is_valid()
        && rect.width >= bounds.width - 8
        && rect.height >= bounds.height - 8
        && (rect.x - bounds.x).abs() <= 8
        && (rect.y - bounds.y).abs() <= 8
}

#[allow(clippy::too_many_arguments)]
fn should_skip_ghost_window(
    title: &str,
    class_name: &str,
    style: u32,
    ex_style: u32,
    rect: Rect,
    desktop_rect: Rect,
    monitors: &[Rect],
    is_popup: bool,
) -> bool {
    if class_name.eq_ignore_ascii_case("Chrome_WidgetWin_0") {
        return true;
    }
    if class_name.eq_ignore_ascii_case("Chrome_WidgetWin_1")
        && title.is_empty()
        && (style & (WS_POPUP.0 | WS_THICKFRAME.0)) == 0
    {
        return true;
    }
    if (ex_style & WS_EX_TOOLWINDOW.0) != 0 && title.is_empty() && !is_popup {
        return true;
    }
    if (ex_style & WS_EX_NOACTIVATE.0) != 0 && title.is_empty() && !is_popup {
        return true;
    }
    let has_frame_or_caption = (style & (WS_CAPTION.0 | WS_THICKFRAME.0)) != 0;
    if title.is_empty()
        && !has_frame_or_caption
        && (covers_bounds_approx(rect, desktop_rect)
            || monitors.iter().any(|&m| covers_bounds_approx(rect, m)))
    {
        return true;
    }
    false
}

fn is_transient_popup_menu(style: u32, class_name: &str, rect: Rect, desktop_rect: Rect) -> bool {
    if class_name.eq_ignore_ascii_case("Shell_TrayWnd")
        || class_name.eq_ignore_ascii_case("Shell_SecondaryTrayWnd")
    {
        return false;
    }
    if class_name == "#32768"
        || class_name.eq_ignore_ascii_case("ComboLBox")
        || class_name.eq_ignore_ascii_case("DropDown")
        || class_name.eq_ignore_ascii_case("Chrome_WidgetWin_2")
    {
        return true;
    }
    if (style & (WS_CAPTION.0 | WS_THICKFRAME.0)) != 0 {
        return false;
    }
    let rect_area = (rect.width.max(0) as i64) * (rect.height.max(0) as i64);
    let desk_area = (desktop_rect.width.max(1) as i64) * (desktop_rect.height.max(1) as i64);
    if rect_area * 100 >= desk_area * 65 {
        return false;
    }
    (style & WS_POPUP.0) != 0 || class_name.to_ascii_lowercase().contains("popup")
}

fn is_modern_composited_class(class_name: &str) -> bool {
    class_name.eq_ignore_ascii_case("CabinetWClass")
        || class_name.eq_ignore_ascii_case("Chrome_WidgetWin_1")
        || class_name.eq_ignore_ascii_case("Chrome_WidgetWin_0")
        || class_name.eq_ignore_ascii_case("MozillaWindowClass")
        || class_name.eq_ignore_ascii_case("ApplicationFrameWindow")
}

fn should_window_occlude(is_fullscreen_untitled: bool, ex_style: u32, class_name: &str) -> bool {
    !is_fullscreen_untitled
        && (ex_style & (WS_EX_LAYERED.0 | WS_EX_TOOLWINDOW.0 | WS_EX_NOACTIVATE.0)) == 0
        && !class_name.eq_ignore_ascii_case("Shell_TrayWnd")
        && !class_name.eq_ignore_ascii_case("Shell_SecondaryTrayWnd")
}

/// Drills live Z-order child HWNDs at `pt` using `ChildWindowFromPointEx` for classic Win32 windows.
/// Modern composited hosts (`CabinetWClass`, `Chrome_WidgetWin_1`, UWP) return empty so UIA owns them.
unsafe fn drill_win32_child_chain(
    root_hwnd: HWND,
    window_rect: Rect,
    class_name: &str,
    pt: Point,
) -> Vec<Rect> {
    if root_hwnd.0.is_null() || is_modern_composited_class(class_name) {
        return Vec::new();
    }

    let mut out = Vec::new();
    let mut cur = root_hwnd;
    let mut cur_rect = window_rect;
    for _ in 0..16 {
        let mut cpt = POINT { x: pt.x, y: pt.y };
        if !ScreenToClient(cur, &mut cpt).as_bool() {
            break;
        }
        let child = ChildWindowFromPointEx(cur, cpt, CWP_SKIPINVISIBLE | CWP_SKIPTRANSPARENT);
        if child.0.is_null() || child == cur {
            break;
        }
        let mut r = RECT::default();
        if GetWindowRect(child, &mut r).is_err() {
            break;
        }
        let raw = Rect::new(r.left, r.top, r.right - r.left, r.bottom - r.top);
        let Some(clipped) = raw.intersect(cur_rect) else {
            break;
        };
        if clipped.width >= MIN_CHILD_REGION_SIZE
            && clipped.height >= MIN_CHILD_REGION_SIZE
            && clipped != window_rect
            && !out.contains(&clipped)
        {
            out.push(clipped);
        }
        cur = child;
        cur_rect = clipped;
    }

    out.sort_by_key(|r| (r.width as i64) * (r.height as i64));
    out
}

unsafe fn read_window_bounds(hwnd: HWND) -> Option<Rect> {
    let mut r = RECT::default();
    let dwm_rect = DwmGetWindowAttribute(
        hwnd,
        DWMWA_EXTENDED_FRAME_BOUNDS,
        (&mut r as *mut RECT).cast::<c_void>(),
        size_of::<RECT>() as u32,
    )
    .ok()
    .map(|_| Rect::new(r.left, r.top, r.right - r.left, r.bottom - r.top))
    .filter(|rc| rc.is_valid());

    let mut rect = match dwm_rect {
        Some(valid) => valid,
        None => {
            if GetWindowRect(hwnd, &mut r).is_err() {
                return None;
            }
            let win_rc = Rect::new(r.left, r.top, r.right - r.left, r.bottom - r.top);
            if !win_rc.is_valid() {
                return None;
            }
            win_rc
        }
    };

    if IsZoomed(hwnd).as_bool() {
        let hmon = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
        let mut mi = MONITORINFO {
            cbSize: size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        if GetMonitorInfoW(hmon, &mut mi).as_bool() {
            let mon_rect = Rect::new(
                mi.rcMonitor.left,
                mi.rcMonitor.top,
                mi.rcMonitor.right - mi.rcMonitor.left,
                mi.rcMonitor.bottom - mi.rcMonitor.top,
            );
            if let Some(clamped) = rect.intersect(mon_rect) {
                rect = clamped;
            }
        }
    }

    rect.is_valid().then_some(rect)
}

unsafe fn read_window_title(hwnd: HWND) -> String {
    let mut buf = [0u16; 256];
    let len = GetWindowTextW(hwnd, &mut buf);
    if len <= 0 {
        String::new()
    } else {
        String::from_utf16_lossy(&buf[..len as usize])
    }
}

unsafe fn read_class_name(hwnd: HWND) -> String {
    let mut buf = [0u16; 128];
    let len = GetClassNameW(hwnd, &mut buf);
    if len <= 0 {
        String::new()
    } else {
        String::from_utf16_lossy(&buf[..len as usize])
    }
}

unsafe fn read_process_basename(pid: u32) -> String {
    if pid == 0 {
        return String::new();
    }
    let Ok(handle) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else {
        return String::new();
    };
    let mut buf = [0u16; MAX_PATH as usize];
    let mut len = buf.len() as u32;
    let ok = QueryFullProcessImageNameW(
        handle,
        PROCESS_NAME_WIN32,
        PWSTR(buf.as_mut_ptr()),
        &mut len,
    )
    .is_ok();
    let _ = CloseHandle(handle);

    if !ok || len == 0 {
        return String::new();
    }
    let full = String::from_utf16_lossy(&buf[..len as usize]);
    Path::new(&full)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or(&full)
        .to_string()
}

fn rect_contains_point(rect: Rect, point: Point) -> bool {
    rect.is_valid()
        && point.x >= rect.x
        && point.x < rect.right()
        && point.y >= rect.y
        && point.y < rect.bottom()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn z_order_hit_test_and_parent_child_stepping() {
        let monitor = Rect::new(0, 0, 1920, 1080);
        let top_win = DetectedRegion {
            rect: Rect::new(100, 100, 800, 600),
            title: "TopWindow".into(),
            process_name: "app.exe".into(),
        };
        let child_btn = Rect::new(120, 140, 120, 40);
        let child_panel = Rect::new(110, 120, 300, 400);
        let back_win = DetectedRegion {
            rect: Rect::new(0, 0, 1200, 900),
            title: "BackWindow".into(),
            process_name: "bg.exe".into(),
        };

        let mut det = Win32RegionDetector::from_synthetic(
            vec![monitor],
            vec![
                (top_win.clone(), vec![child_panel, child_btn]),
                (back_win, vec![]),
            ],
        );

        let hit = det.detect_at(Point::new(150, 150)).unwrap();
        // Defaults calmly to the structured child_panel, ignoring tiny child_btn.
        assert_eq!(hit.rect, child_panel);
        assert_eq!(hit.title, "TopWindow");

        assert_eq!(det.step_parent(), Some(top_win.rect));
        assert_eq!(det.step_parent(), Some(monitor));
        // Clamped at top of hierarchy.
        assert_eq!(det.step_parent(), Some(monitor));

        assert_eq!(det.step_child(Point::new(150, 150)), Some(top_win.rect));
        assert_eq!(det.step_child(Point::new(150, 150)), Some(child_panel));
        // Scroll down can still drill into child_btn manually.
        assert_eq!(det.step_child(Point::new(150, 150)), Some(child_btn));
    }

    #[test]
    fn live_snapshot_desktop_completes_quickly() {
        let mut det = Win32RegionDetector::new();
        let t0 = Instant::now();
        det.snapshot_desktop();
        assert!(t0.elapsed().as_millis() < 1000);
    }

    #[test]
    fn layered_and_tool_windows_never_occlude_windows_behind() {
        assert!(!should_window_occlude(true, 0, "ApplicationFrameWindow"));
        assert!(!should_window_occlude(
            false,
            WS_EX_LAYERED.0,
            "SomeOverlay"
        ));
        assert!(!should_window_occlude(
            false,
            WS_EX_TOOLWINDOW.0,
            "FloatingToolbar"
        ));
        assert!(!should_window_occlude(
            false,
            WS_EX_NOACTIVATE.0,
            "PopupStub"
        ));
        assert!(!should_window_occlude(false, 0, "Shell_TrayWnd"));
        assert!(!should_window_occlude(false, 0, "Shell_SecondaryTrayWnd"));
        assert!(should_window_occlude(false, 0, "CabinetWClass"));
        assert!(should_window_occlude(false, 0, "Chrome_WidgetWin_1"));
    }

    #[test]
    fn transient_popup_classification_distinguishes_menus_and_fullscreen_apps() {
        let desk = Rect::new(0, 0, 1920, 1080);
        let menu_rect = Rect::new(400, 300, 240, 320);
        let fs_rect = Rect::new(0, 0, 1920, 1080);

        assert!(is_transient_popup_menu(
            WS_POPUP.0, "#32768", menu_rect, desk
        ));
        assert!(is_transient_popup_menu(
            WS_POPUP.0,
            "Qt5QWindowPopupDropShadowSaveBits",
            menu_rect,
            desk
        ));
        assert!(!is_transient_popup_menu(
            WS_POPUP.0,
            "Shell_TrayWnd",
            Rect::new(0, 1032, 1920, 48),
            desk
        ));
        assert!(!is_transient_popup_menu(
            WS_POPUP.0 | WS_CAPTION.0,
            "DialogClass",
            menu_rect,
            desk
        ));
        assert!(!is_transient_popup_menu(
            WS_POPUP.0,
            "BorderlessGame",
            fs_rect,
            desk
        ));
    }

    #[test]
    fn ghost_window_filtering_rejects_helpers_and_keeps_real_windows() {
        let desk = Rect::new(0, 0, 1920, 1080);
        let mons = [desk];
        let full = Rect::new(0, 0, 1920, 1080);
        let normal = Rect::new(120, 80, 1100, 760);

        // Fullscreen untitled non-caption overlay ghost -> skip
        assert!(should_skip_ghost_window(
            "",
            "ScreenDimOverlay",
            WS_POPUP.0,
            0,
            full,
            desk,
            &mons,
            false
        ));
        // Chrome helper windows -> skip
        assert!(should_skip_ghost_window(
            "Hidden",
            "Chrome_WidgetWin_0",
            0,
            0,
            normal,
            desk,
            &mons,
            false
        ));
        assert!(should_skip_ghost_window(
            "",
            "Chrome_WidgetWin_1",
            0,
            0,
            normal,
            desk,
            &mons,
            false
        ));
        // Real Chrome & Explorer windows -> keep
        assert!(!should_skip_ghost_window(
            "Google Chrome",
            "Chrome_WidgetWin_1",
            WS_CAPTION.0 | WS_THICKFRAME.0,
            0,
            normal,
            desk,
            &mons,
            false
        ));
        assert!(!should_skip_ghost_window(
            "文件资源管理器",
            "CabinetWClass",
            WS_CAPTION.0 | WS_THICKFRAME.0,
            0,
            normal,
            desk,
            &mons,
            false
        ));
        // Real context menu popup with empty title + WS_EX_TOOLWINDOW -> keep
        let menu = Rect::new(300, 300, 220, 260);
        assert!(!should_skip_ghost_window(
            "",
            "#32768",
            WS_POPUP.0,
            WS_EX_TOOLWINDOW.0,
            menu,
            desk,
            &mons,
            true
        ));
    }

    #[test]
    fn build_hierarchy_retains_drained_uia_result_without_dropping() {
        let monitor = Rect::new(0, 0, 1920, 1080);
        let explorer_win = DetectedRegion {
            rect: Rect::new(100, 100, 1000, 700),
            title: "文件资源管理器".into(),
            process_name: "explorer.exe".into(),
        };
        let uia_item = Rect::new(320, 260, 180, 36);
        let uia_pane = Rect::new(300, 220, 760, 540);

        let mut det = Win32RegionDetector::from_synthetic(
            vec![monitor],
            vec![(explorer_win.clone(), vec![])],
        );

        let pt = Point::new(350, 275);
        det.uia_tx
            .send(UiaQueryResult {
                seq: 1,
                hwnd_raw: 0,
                point: pt,
                rects: vec![uia_pane, uia_item],
            })
            .unwrap();

        let hit = det.detect_at(pt).unwrap();
        assert_eq!(hit.rect, uia_pane);
        assert_eq!(det.step_parent(), Some(explorer_win.rect));
        assert_eq!(det.step_child(pt), Some(uia_pane));
        assert_eq!(det.step_child(pt), Some(uia_item));
    }

    #[test]
    fn default_hover_ignores_tiny_dom_fragments_and_picks_modal_dialog() {
        let monitor = Rect::new(0, 0, 2487, 1440);
        let browser_win = DetectedRegion {
            rect: Rect::new(120, 60, 2210, 1290),
            title: "Microsoft Edge".into(),
            process_name: "msedge.exe".into(),
        };
        let tiny_input = Rect::new(820, 620, 190, 184);
        let tiny_group = Rect::new(825, 625, 163, 146);
        let modal_dialog = Rect::new(780, 220, 850, 860);

        let mut det =
            Win32RegionDetector::from_synthetic(vec![monitor], vec![(browser_win.clone(), vec![])]);

        let pt = Point::new(860, 680);
        det.uia_tx
            .send(UiaQueryResult {
                seq: 1,
                hwnd_raw: 0,
                point: pt,
                rects: vec![tiny_group, tiny_input, modal_dialog],
            })
            .unwrap();

        let hit = det.detect_at(pt).unwrap();
        assert_eq!(hit.rect, modal_dialog);
        assert_eq!(det.step_parent(), Some(browser_win.rect));
        assert_eq!(det.step_child(pt), Some(modal_dialog));
        assert_eq!(det.step_child(pt), Some(tiny_input));
    }
}
