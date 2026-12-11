use std::cell::RefCell;
use std::ffi::c_void;
use std::path::PathBuf;
use std::time::{Duration, Instant, SystemTime};

use anyhow::{anyhow, Result};
use capture::enumerate_monitors;
use input_hook::{Hotkey, Modifiers, RegisteredHotkey};
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{
    CloseHandle, GetLastError, COLORREF, ERROR_ALREADY_EXISTS, HANDLE, HINSTANCE, HWND, LPARAM,
    LRESULT, POINT, RECT, WPARAM,
};
use windows::Win32::Graphics::Dwm::{
    DwmSetWindowAttribute, DWMNCRP_ENABLED, DWMWA_BORDER_COLOR, DWMWA_NCRENDERING_POLICY,
    DWMWA_USE_IMMERSIVE_DARK_MODE, DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND,
};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, BitBlt, CreateBitmap, CreateCompatibleBitmap, CreateCompatibleDC, CreateFontW,
    CreatePen, CreateSolidBrush, DeleteDC, DeleteObject, DrawTextW, EndPaint, FillRect,
    InvalidateRect, LineTo, MoveToEx, RoundRect, ScreenToClient, SelectObject, SetBkMode,
    SetTextColor, CLEARTYPE_QUALITY, CLIP_DEFAULT_PRECIS, DEFAULT_CHARSET, DEFAULT_PITCH,
    DT_CALCRECT, DT_CENTER, DT_END_ELLIPSIS, DT_LEFT, DT_NOPREFIX, DT_RIGHT, DT_SINGLELINE,
    DT_VCENTER, FF_SWISS, HBITMAP, OUT_DEFAULT_PRECIS, PAINTSTRUCT, PS_SOLID, SRCCOPY, TRANSPARENT,
};
use windows::Win32::System::DataExchange::COPYDATASTRUCT;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::{
    CreateMutexW, GetCurrentProcess, ProcessPowerThrottling, SetPriorityClass,
    SetProcessInformation, SetProcessWorkingSetSize, ABOVE_NORMAL_PRIORITY_CLASS,
    PROCESS_POWER_THROTTLING_CURRENT_VERSION, PROCESS_POWER_THROTTLING_EXECUTION_SPEED,
    PROCESS_POWER_THROTTLING_STATE,
};
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::VK_ESCAPE;
use windows::Win32::UI::Shell::{
    Shell_NotifyIconW, NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, NIM_MODIFY,
    NOTIFYICONDATAW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateIconIndirect, CreateWindowExW, DefWindowProcW, DestroyIcon, DestroyWindow,
    DispatchMessageW, GetClientRect, GetCursorPos, GetMessageW, GetWindowLongPtrW, IsWindow,
    KillTimer, LoadCursorW, LoadIconW, PostMessageW, PostQuitMessage, RegisterClassW,
    RegisterWindowMessageW, SetCursor, SetForegroundWindow, SetTimer, SetWindowLongPtrW,
    SetWindowPos, ShowWindow, TranslateMessage, GWLP_USERDATA, HICON, HWND_BROADCAST, HWND_TOPMOST,
    ICONINFO, IDC_ARROW, IDI_APPLICATION, MSG, SWP_NOACTIVATE, SW_SHOW, WINDOW_EX_STYLE,
    WINDOW_STYLE, WM_ACTIVATE, WM_APP, WM_COPYDATA, WM_DESTROY, WM_ERASEBKGND, WM_HOTKEY,
    WM_KEYDOWN, WM_KILLFOCUS, WM_LBUTTONDBLCLK, WM_LBUTTONUP, WM_MOUSEMOVE, WM_NCDESTROY, WM_PAINT,
    WM_RBUTTONUP, WM_SETCURSOR, WM_TIMER, WNDCLASSW, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
};

use crate::config::{parse_hotkey, AppConfig};
use crate::notify;
use crate::ocr_server::OcrServerGuard;
use crate::snip_host;
use crate::{
    spawn_history_child, spawn_pin_clipboard_child, spawn_settings_child, spawn_snip_child,
    spawn_snip_host_child, OcrEngineKind,
};

const HOTKEY_CAPTURE_ID: i32 = 1;
const HOTKEY_OCR_ID: i32 = 2;
const HOTKEY_PIN_CLIP_ID: i32 = 3;
const HOTKEY_TOGGLE_PINS_ID: i32 = 4;
const HOTKEY_RECORD_ID: i32 = 5;
const HOTKEY_RESTORE_PIN_ID: i32 = 6;
const TRAY_ICON_ID: u32 = 1;
const TRAY_RETRY_TIMER_ID: usize = 1;
const CONFIG_POLL_TIMER_ID: usize = 2;
const WM_TRAY_ICON: u32 = WM_APP + 1;
const WM_TRAY_MENU_CMD: u32 = WM_APP + 2;

const CMD_SNIP: u32 = 1001;
const CMD_SNIP_OCR: u32 = 1002;
const CMD_OPEN_SAVE_DIR: u32 = 1006;
const CMD_EXIT: u32 = 1007;
const CMD_SETTINGS: u32 = 1008;
const CMD_HISTORY: u32 = 1009;
const CMD_PIN_CLIP: u32 = 1010;
const CMD_TOGGLE_PINS: u32 = 1011;
const CMD_RECORD: u32 = 1012;
const CMD_RESTORE_PIN: u32 = 1013;
const CMD_CHECK_UPDATE: u32 = 1014;
const TRAY_MENU_CLASS: PCWSTR = w!("FlashPinTrayMenuClass");
const BASE_MENU_HEADER_H: i32 = 34;
const BASE_MENU_ITEM_H: i32 = 34;
const BASE_MENU_SEP_H: i32 = 11;
const BASE_MENU_PAD_Y: i32 = 8;
const BASE_MENU_WIDTH: i32 = 264;

pub(crate) struct TrayConfig {
    pub engine: OcrEngineKind,
    pub models_dir: Option<PathBuf>,
    pub lang: Option<String>,
    pub snip_hotkey: String,
    pub ocr_hotkey: String,
    pub pin_clipboard_hotkey: String,
    pub toggle_pins_hotkey: String,
    pub record_hotkey: String,
    pub save_dir: String,
    pub resident_ocr: bool,
    pub no_single_instance: bool,
}

struct TrayState {
    engine: OcrEngineKind,
    models_dir: Option<PathBuf>,
    lang: Option<String>,
    snip_hotkey_label: String,
    ocr_hotkey_label: String,
    pin_clip_hotkey_label: String,
    toggle_pins_hotkey_label: String,
    record_hotkey_label: String,
    pins_hidden: bool,
    save_dir: String,
    resident_ocr: bool,
    cap_hk: Option<RegisteredHotkey>,
    ocr_hk: Option<RegisteredHotkey>,
    pin_clip_hk: Option<RegisteredHotkey>,
    toggle_pins_hk: Option<RegisteredHotkey>,
    record_hk: Option<RegisteredHotkey>,
    _restore_pin_hk: Option<RegisteredHotkey>,
    ocr_server: Option<OcrServerGuard>,
    snip_host_child: Option<std::process::Child>,
    last_host_spawn: Option<Instant>,
    last_cfg_mtime: Option<SystemTime>,
    taskbar_created_msg: u32,
    nid: NOTIFYICONDATAW,
    tray_added: bool,
    active_menu_hwnd: Option<isize>,
}

thread_local! {
    static TRAY_STATE: RefCell<Option<TrayState>> = const { RefCell::new(None) };
}

struct MutexGuard(HANDLE);

impl Drop for MutexGuard {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

struct TrayCleanupGuard {
    hwnd: HWND,
    icon: Option<HICON>,
}

impl Drop for TrayCleanupGuard {
    fn drop(&mut self) {
        let state = TRAY_STATE.with(|cell| cell.borrow_mut().take());
        unsafe {
            let _ = KillTimer(Some(self.hwnd), TRAY_RETRY_TIMER_ID);
            let _ = KillTimer(Some(self.hwnd), CONFIG_POLL_TIMER_ID);
            if let Some(mut st) = state {
                if let Some(mhwnd_raw) = st.active_menu_hwnd.take() {
                    let mhwnd = HWND(mhwnd_raw as *mut c_void);
                    if IsWindow(Some(mhwnd)).as_bool() {
                        let _ = DestroyWindow(mhwnd);
                    }
                }
                st.cap_hk.take();
                st.ocr_hk.take();
                st.pin_clip_hk.take();
                st.toggle_pins_hk.take();
                st.record_hk.take();
                st.ocr_server.take();
                snip_host::try_shutdown_prewarmed_host();
                if let Some(mut child) = st.snip_host_child.take() {
                    std::thread::sleep(std::time::Duration::from_millis(80));
                    if let Ok(None) = child.try_wait() {
                        let _ = child.kill();
                    }
                    let _ = child.wait();
                }
                if st.tray_added {
                    let _ = Shell_NotifyIconW(NIM_DELETE, &st.nid);
                }
            }
            let _ = DestroyWindow(self.hwnd);
            if let Some(icon) = self.icon {
                let _ = DestroyIcon(icon);
            }
        }
    }
}

fn register_hotkey_with_fallback(
    id: i32,
    spec: &str,
    fallback_vk: u32,
    fallback_label: &str,
) -> (Option<RegisteredHotkey>, String) {
    if let Ok((mods, vk)) = parse_hotkey(spec) {
        if let Ok(hk) = RegisteredHotkey::register(Hotkey {
            id,
            modifiers: mods,
            vk,
        }) {
            return (Some(hk), spec.to_string());
        }
    }
    let hk = RegisteredHotkey::register(Hotkey {
        id,
        modifiers: Modifiers::ctrl_alt(),
        vk: fallback_vk,
    })
    .ok();
    (hk, fallback_label.to_string())
}

fn build_ocr_server(
    resident_ocr: bool,
    engine: OcrEngineKind,
    models_dir: Option<&PathBuf>,
    lang: Option<&String>,
) -> Option<OcrServerGuard> {
    if !resident_ocr {
        return None;
    }
    match OcrServerGuard::start(engine, models_dir.cloned(), lang.cloned()) {
        Ok(guard) => Some(guard),
        Err(e) => {
            eprintln!("Warning: resident OCR server unavailable: {e}");
            None
        }
    }
}

fn read_cfg_mtime() -> Option<SystemTime> {
    std::fs::metadata(AppConfig::config_path())
        .and_then(|m| m.modified())
        .ok()
}

pub(crate) fn run_tray(config: TrayConfig) -> Result<()> {
    let _single_instance_guard = if !config.no_single_instance {
        let handle =
            unsafe { CreateMutexW(None, false, w!("Local\\FlashPin_SingleInstance_Mutex")) }?;
        let already = unsafe { GetLastError() } == ERROR_ALREADY_EXISTS;
        if already {
            unsafe {
                let _ = CloseHandle(handle);
            }
            println!("flashpin is already running in the system tray.");
            return Ok(());
        }
        Some(MutexGuard(handle))
    } else {
        None
    };

    // Prevent Windows 11 EcoQoS / background power throttling from pinning resident OCR to E-cores.
    unsafe {
        let state = PROCESS_POWER_THROTTLING_STATE {
            Version: PROCESS_POWER_THROTTLING_CURRENT_VERSION,
            ControlMask: PROCESS_POWER_THROTTLING_EXECUTION_SPEED,
            StateMask: 0,
        };
        let _ = SetProcessInformation(
            GetCurrentProcess(),
            ProcessPowerThrottling,
            &state as *const _ as *const c_void,
            std::mem::size_of::<PROCESS_POWER_THROTTLING_STATE>() as u32,
        );
        let _ = SetPriorityClass(GetCurrentProcess(), ABOVE_NORMAL_PRIORITY_CLASS);
    }

    let (cap_hk, snip_hotkey_label) = register_hotkey_with_fallback(
        HOTKEY_CAPTURE_ID,
        &config.snip_hotkey,
        b'S' as u32,
        "Ctrl+Alt+S",
    );
    let (ocr_hk, ocr_hotkey_label) =
        register_hotkey_with_fallback(HOTKEY_OCR_ID, &config.ocr_hotkey, b'O' as u32, "Ctrl+Alt+O");
    let (pin_clip_hk, pin_clip_hotkey_label) = register_hotkey_with_fallback(
        HOTKEY_PIN_CLIP_ID,
        &config.pin_clipboard_hotkey,
        0x72, // VK_F3
        "F3",
    );
    let (toggle_pins_hk, toggle_pins_hotkey_label) = (
        parse_hotkey(&config.toggle_pins_hotkey)
            .ok()
            .and_then(|(modifiers, vk)| {
                RegisteredHotkey::register(Hotkey {
                    id: HOTKEY_TOGGLE_PINS_ID,
                    modifiers,
                    vk,
                })
                .ok()
            }),
        config.toggle_pins_hotkey.clone(),
    );
    let (record_hk, record_hotkey_label) = register_hotkey_with_fallback(
        HOTKEY_RECORD_ID,
        &config.record_hotkey,
        b'G' as u32,
        "Ctrl+Alt+G",
    );
    let restore_pin_hk = parse_hotkey("Ctrl+Shift+T")
        .ok()
        .and_then(|(modifiers, vk)| {
            RegisteredHotkey::register(Hotkey {
                id: HOTKEY_RESTORE_PIN_ID,
                modifiers,
                vk,
            })
            .ok()
        });

    let hmod = unsafe { GetModuleHandleW(None) }?;
    let hinstance = HINSTANCE(hmod.0);
    let class_name = w!("FlashPinTrayWindowClass");

    let wc = WNDCLASSW {
        lpfnWndProc: Some(tray_wnd_proc),
        hInstance: hinstance,
        hCursor: unsafe { LoadCursorW(None, IDC_ARROW).unwrap_or_default() },
        lpszClassName: class_name,
        ..Default::default()
    };
    let atom = unsafe { RegisterClassW(&wc) };
    if atom == 0 {
        return Err(anyhow!("RegisterClassW failed for tray window"));
    }

    let hwnd = unsafe {
        CreateWindowExW(
            WINDOW_EX_STYLE::default(),
            class_name,
            w!("闪贴 FlashPin"),
            WINDOW_STYLE::default(),
            0,
            0,
            0,
            0,
            None,
            None,
            Some(hinstance),
            None,
        )
    }?;

    let (hicon, owns_icon) = create_tray_icon()?;
    let taskbar_created_msg = unsafe { RegisterWindowMessageW(w!("TaskbarCreated")) };

    let mut nid = NOTIFYICONDATAW {
        cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: hwnd,
        uID: TRAY_ICON_ID,
        uFlags: NIF_ICON | NIF_MESSAGE | NIF_TIP,
        uCallbackMessage: WM_TRAY_ICON,
        hIcon: hicon,
        ..Default::default()
    };
    write_wide_tip(
        &mut nid.szTip,
        &format!("闪贴 FlashPin | {snip_hotkey_label} 截图 | {ocr_hotkey_label} OCR"),
    );

    let tray_added = unsafe { Shell_NotifyIconW(NIM_ADD, &nid) }.as_bool();
    unsafe {
        if !tray_added {
            let _ = SetTimer(Some(hwnd), TRAY_RETRY_TIMER_ID, 3000, None);
        }
        let _ = SetTimer(Some(hwnd), CONFIG_POLL_TIMER_ID, 1500, None);
    }

    let ocr_server = build_ocr_server(
        config.resident_ocr,
        config.engine,
        config.models_dir.as_ref(),
        config.lang.as_ref(),
    );
    // Keep background footprint tiny: launch `--snip-host` on first capture/pin instead of at boot.
    let snip_host_child = None;

    TRAY_STATE.with(|cell| {
        *cell.borrow_mut() = Some(TrayState {
            engine: config.engine,
            models_dir: config.models_dir,
            lang: config.lang,
            snip_hotkey_label: snip_hotkey_label.clone(),
            ocr_hotkey_label: ocr_hotkey_label.clone(),
            pin_clip_hotkey_label: pin_clip_hotkey_label.clone(),
            toggle_pins_hotkey_label: toggle_pins_hotkey_label.clone(),
            record_hotkey_label: record_hotkey_label.clone(),
            pins_hidden: false,
            save_dir: config.save_dir,
            resident_ocr: config.resident_ocr,
            cap_hk,
            ocr_hk,
            pin_clip_hk,
            toggle_pins_hk,
            record_hk,
            _restore_pin_hk: restore_pin_hk,
            ocr_server,
            snip_host_child,
            last_host_spawn: None,
            last_cfg_mtime: read_cfg_mtime(),
            taskbar_created_msg,
            nid,
            tray_added,
            active_menu_hwnd: None,
        });
    });

    unsafe {
        let _ = SetProcessWorkingSetSize(GetCurrentProcess(), usize::MAX, usize::MAX);
    }

    let _cleanup = TrayCleanupGuard {
        hwnd,
        icon: owns_icon.then_some(hicon),
    };

    println!(
        "flashpin tray running ({snip_hotkey_label} = --snip, {ocr_hotkey_label} = --snip --auto-ocr). Right-click the tray icon to exit."
    );

    if !config.no_single_instance {
        let cfg = AppConfig::load();
        if cfg.auto_check_update && !cfg.update_manifest_url.trim().is_empty() {
            let url = cfg.update_manifest_url.clone();
            std::thread::spawn(move || {
                std::thread::sleep(std::time::Duration::from_secs(12));
                if let Ok(crate::updater::UpdateCheckOutcome::Available(m)) =
                    crate::updater::check_for_update(&url)
                {
                    notify::show_desktop_toast(
                        &format!("发现 闪贴 v{}", m.version),
                        "请在「偏好设置 → 关于与更新」一键热更新",
                    );
                }
            });
        }
    }

    unsafe {
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            if msg.message == WM_HOTKEY {
                match msg.wParam.0 as i32 {
                    HOTKEY_CAPTURE_ID | HOTKEY_RECORD_ID => launch_snip_from_state(false),
                    HOTKEY_OCR_ID => launch_snip_from_state(true),
                    HOTKEY_PIN_CLIP_ID => {
                        let _ = spawn_pin_clipboard_child();
                    }
                    HOTKEY_TOGGLE_PINS_ID => toggle_all_pins_from_state(),
                    HOTKEY_RESTORE_PIN_ID => restore_last_pin_from_tray(),
                    _ => {}
                }
            }
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }

    Ok(())
}

unsafe extern "system" fn tray_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let taskbar_msg = TRAY_STATE.with(|cell| {
        cell.borrow()
            .as_ref()
            .map(|st| st.taskbar_created_msg)
            .unwrap_or(0)
    });

    if taskbar_msg != 0 && msg == taskbar_msg {
        TRAY_STATE.with(|cell| {
            if let Some(st) = cell.borrow_mut().as_mut() {
                if Shell_NotifyIconW(NIM_ADD, &st.nid).as_bool() {
                    st.tray_added = true;
                    let _ = KillTimer(Some(hwnd), TRAY_RETRY_TIMER_ID);
                }
            }
        });
        return LRESULT(0);
    }

    match msg {
        WM_TIMER if wparam.0 == TRAY_RETRY_TIMER_ID => {
            TRAY_STATE.with(|cell| {
                if let Some(st) = cell.borrow_mut().as_mut() {
                    if !st.tray_added && Shell_NotifyIconW(NIM_ADD, &st.nid).as_bool() {
                        st.tray_added = true;
                        let _ = KillTimer(Some(hwnd), TRAY_RETRY_TIMER_ID);
                    }
                }
            });
            LRESULT(0)
        }
        WM_TIMER if wparam.0 == CONFIG_POLL_TIMER_ID => {
            poll_reload_config();
            LRESULT(0)
        }
        WM_TRAY_ICON => {
            let event = (lparam.0 as u32) & 0xFFFF;
            match event {
                WM_LBUTTONUP | WM_LBUTTONDBLCLK => {
                    launch_snip_from_state(false);
                }
                WM_RBUTTONUP => {
                    show_tray_menu(hwnd);
                }
                _ => {}
            }
            LRESULT(0)
        }
        WM_TRAY_MENU_CMD => {
            dispatch_tray_command(wparam.0 as u32);
            LRESULT(0)
        }
        WM_COPYDATA => {
            if lparam.0 != 0 {
                let cds = &*(lparam.0 as *const COPYDATASTRUCT);
                if cds.dwData == notify::TOAST_COPYDATA_TAG
                    && !cds.lpData.is_null()
                    && cds.cbData > 0
                    && cds.cbData < 16384
                {
                    let slice =
                        std::slice::from_raw_parts(cds.lpData as *const u8, cds.cbData as usize);
                    if let Ok(wire) = std::str::from_utf8(slice) {
                        let (title, body) = wire.split_once('\n').unwrap_or((wire, ""));
                        notify::show_desktop_toast_local(title, body);
                    }
                    return LRESULT(1);
                }
            }
            LRESULT(0)
        }
        WM_DESTROY => {
            PostQuitMessage(0);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

fn poll_reload_config() {
    let cur_mtime = read_cfg_mtime();
    TRAY_STATE.with(|cell| {
        let mut borrow = cell.borrow_mut();
        let Some(st) = borrow.as_mut() else {
            return;
        };
        if cur_mtime.is_none() || cur_mtime == st.last_cfg_mtime {
            return;
        }
        st.last_cfg_mtime = cur_mtime;

        let Ok(cfg) = AppConfig::load_from(&AppConfig::config_path()) else {
            return;
        };
        let new_engine = cfg.ocr_engine_kind();
        let new_resident = cfg.resident_ocr;
        st.save_dir = cfg.save_dir.clone();

        if cfg.snip_hotkey != st.snip_hotkey_label {
            st.cap_hk.take();
            let (hk, lbl) = register_hotkey_with_fallback(
                HOTKEY_CAPTURE_ID,
                &cfg.snip_hotkey,
                b'S' as u32,
                "Ctrl+Alt+S",
            );
            st.cap_hk = hk;
            st.snip_hotkey_label = lbl;
        }
        if cfg.ocr_hotkey != st.ocr_hotkey_label {
            st.ocr_hk.take();
            let (hk, lbl) = register_hotkey_with_fallback(
                HOTKEY_OCR_ID,
                &cfg.ocr_hotkey,
                b'O' as u32,
                "Ctrl+Alt+O",
            );
            st.ocr_hk = hk;
            st.ocr_hotkey_label = lbl;
        }
        if cfg.pin_clipboard_hotkey != st.pin_clip_hotkey_label {
            st.pin_clip_hk.take();
            let (hk, lbl) = register_hotkey_with_fallback(
                HOTKEY_PIN_CLIP_ID,
                &cfg.pin_clipboard_hotkey,
                0x72,
                "F3",
            );
            st.pin_clip_hk = hk;
            st.pin_clip_hotkey_label = lbl;
        }
        if cfg.toggle_pins_hotkey != st.toggle_pins_hotkey_label {
            st.toggle_pins_hk.take();
            st.toggle_pins_hk =
                parse_hotkey(&cfg.toggle_pins_hotkey)
                    .ok()
                    .and_then(|(modifiers, vk)| {
                        RegisteredHotkey::register(Hotkey {
                            id: HOTKEY_TOGGLE_PINS_ID,
                            modifiers,
                            vk,
                        })
                        .ok()
                    });
            st.toggle_pins_hotkey_label = cfg.toggle_pins_hotkey.clone();
        }
        if cfg.record_hotkey != st.record_hotkey_label {
            st.record_hk.take();
            let (hk, lbl) = register_hotkey_with_fallback(
                HOTKEY_RECORD_ID,
                &cfg.record_hotkey,
                b'G' as u32,
                "Ctrl+Alt+G",
            );
            st.record_hk = hk;
            st.record_hotkey_label = lbl;
        }

        if new_engine != st.engine || new_resident != st.resident_ocr {
            st.engine = new_engine;
            st.resident_ocr = new_resident;
            st.ocr_server.take();
            st.ocr_server = build_ocr_server(
                st.resident_ocr,
                st.engine,
                st.models_dir.as_ref(),
                st.lang.as_ref(),
            );
        }

        write_wide_tip(
            &mut st.nid.szTip,
            &format!(
                "闪贴 FlashPin | {} 截图 | {} OCR",
                st.snip_hotkey_label, st.ocr_hotkey_label
            ),
        );
        if st.tray_added {
            unsafe {
                let _ = Shell_NotifyIconW(NIM_MODIFY, &st.nid);
            }
        }
    });
}

fn launch_snip_from_state(auto_ocr: bool) {
    let params = TRAY_STATE.with(|cell| {
        cell.borrow()
            .as_ref()
            .map(|st| (st.engine, st.models_dir.clone(), st.lang.clone()))
    });
    if let Some((engine, models_dir, lang)) = params {
        if snip_host::try_trigger_prewarmed_snip(auto_ocr, engine) {
            return;
        }
        enum LaunchOutcome {
            Debounced,
            SpawnedHost,
            FailedHost,
        }
        let outcome = TRAY_STATE.with(|cell| {
            let mut guard = cell.borrow_mut();
            let Some(st) = guard.as_mut() else {
                return LaunchOutcome::FailedHost;
            };
            let alive = st
                .snip_host_child
                .as_mut()
                .and_then(|c| c.try_wait().ok())
                .is_some_and(|s| s.is_none());
            if alive
                && st
                    .last_host_spawn
                    .is_some_and(|t| t.elapsed() < Duration::from_millis(600))
            {
                return LaunchOutcome::Debounced;
            }
            if !alive {
                st.snip_host_child = None;
            }
            match spawn_snip_host_child(
                st.models_dir.as_deref(),
                st.lang.as_deref(),
                Some((auto_ocr, engine)),
            ) {
                Ok(child) => {
                    st.snip_host_child = Some(child);
                    st.last_host_spawn = Some(Instant::now());
                    LaunchOutcome::SpawnedHost
                }
                Err(_) => LaunchOutcome::FailedHost,
            }
        });
        if matches!(outcome, LaunchOutcome::FailedHost) {
            if let Err(e) =
                spawn_snip_child(auto_ocr, engine, models_dir.as_deref(), lang.as_deref())
            {
                eprintln!("Error launching snip overlay from tray: {e}");
            }
        }
    }
}

struct TrayMenuEntry {
    id: u32,
    icon: &'static str,
    label: String,
    hotkey: String,
    is_sep: bool,
    is_header: bool,
    is_danger: bool,
    top_y: i32,
    bottom_y: i32,
}

struct TrayMenuPopupState {
    parent_hwnd: HWND,
    scale: f32,
    items: Vec<TrayMenuEntry>,
    hovered_idx: Option<usize>,
}

fn hit_test_menu_item(items: &[TrayMenuEntry], y: i32) -> Option<usize> {
    items
        .iter()
        .position(|it| !it.is_sep && !it.is_header && y >= it.top_y && y < it.bottom_y)
}

unsafe extern "system" fn tray_menu_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut TrayMenuPopupState;

    match msg {
        WM_ERASEBKGND => LRESULT(1),
        WM_SETCURSOR => {
            if let Ok(cur) = LoadCursorW(None, IDC_ARROW) {
                let _ = SetCursor(Some(cur));
            }
            LRESULT(1)
        }
        WM_MOUSEMOVE => {
            if !ptr.is_null() {
                let state = &mut *ptr;
                let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
                let next = hit_test_menu_item(&state.items, y);
                if next != state.hovered_idx {
                    state.hovered_idx = next;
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
                        if pt.x >= rc.left && pt.x < rc.right && pt.y >= rc.top && pt.y < rc.bottom
                        {
                            hit_test_menu_item(&state.items, pt.y)
                        } else {
                            None
                        };
                    if next != state.hovered_idx {
                        state.hovered_idx = next;
                        let _ = InvalidateRect(Some(hwnd), None, false);
                    }
                }
            }
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            if !ptr.is_null() {
                let state = &*ptr;
                let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
                if let Some(idx) = hit_test_menu_item(&state.items, y) {
                    let cmd = state.items[idx].id;
                    let parent = state.parent_hwnd;
                    let _ = KillTimer(Some(hwnd), 1);
                    let _ = DestroyWindow(hwnd);
                    let _ = PostMessageW(
                        Some(parent),
                        WM_TRAY_MENU_CMD,
                        WPARAM(cmd as usize),
                        LPARAM(0),
                    );
                    return LRESULT(0);
                }
            }
            let _ = KillTimer(Some(hwnd), 1);
            let _ = DestroyWindow(hwnd);
            LRESULT(0)
        }
        WM_RBUTTONUP => {
            let _ = KillTimer(Some(hwnd), 1);
            let _ = DestroyWindow(hwnd);
            LRESULT(0)
        }
        WM_KEYDOWN => {
            if wparam.0 == VK_ESCAPE.0 as usize {
                let _ = KillTimer(Some(hwnd), 1);
                let _ = DestroyWindow(hwnd);
            }
            LRESULT(0)
        }
        WM_ACTIVATE => {
            if (wparam.0 & 0xFFFF) == 0 {
                let _ = KillTimer(Some(hwnd), 1);
                let _ = DestroyWindow(hwnd);
            }
            LRESULT(0)
        }
        WM_KILLFOCUS => {
            let _ = KillTimer(Some(hwnd), 1);
            let _ = DestroyWindow(hwnd);
            LRESULT(0)
        }
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            let hdc = BeginPaint(hwnd, &mut ps);
            let mut rc = RECT::default();
            let _ = GetClientRect(hwnd, &mut rc);
            let w = (rc.right - rc.left).max(1);
            let h = (rc.bottom - rc.top).max(1);

            let mem_dc = CreateCompatibleDC(Some(hdc));
            let mem_bmp = CreateCompatibleBitmap(hdc, w, h);
            let old_bmp = SelectObject(mem_dc, mem_bmp.into());

            let bg_brush = CreateSolidBrush(COLORREF(0x00FF_FFFF));
            let hover_brush = CreateSolidBrush(COLORREF(0x00F6_F4F3)); // #F3F4F6 in BGR
            let danger_hover_brush = CreateSolidBrush(COLORREF(0x00F2_F2FE)); // #FEF2F2 in BGR
            let pill_brush = CreateSolidBrush(COLORREF(0x00F6_F4F4)); // #F4F4F6 in BGR
            let sep_pen = CreatePen(PS_SOLID, 1, COLORREF(0x00F2_EEEC)); // #ECEEF2 in BGR

            let _ = FillRect(mem_dc, &rc, bg_brush);

            if !ptr.is_null() {
                let state = &*ptr;
                let s = state.scale;
                let sc = |v: f32| (v * s).round() as i32;
                let _ = SetBkMode(mem_dc, TRANSPARENT);

                let icon_font = CreateFontW(
                    -sc(14.0).max(12),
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
                let label_font = CreateFontW(
                    -sc(13.0).max(11),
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
                let header_font = CreateFontW(
                    -sc(12.5).max(11),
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
                let hk_font = CreateFontW(
                    -sc(11.0).max(10),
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

                let old_font = SelectObject(mem_dc, label_font.into());
                let pad_x = sc(8.0);
                let radius = sc(7.0);
                let pill_radius = sc(5.0);
                for (idx, item) in state.items.iter().enumerate() {
                    if item.is_sep {
                        let cy = (item.top_y + item.bottom_y) / 2;
                        let old_p = SelectObject(mem_dc, sep_pen.into());
                        let _ = MoveToEx(mem_dc, sc(14.0), cy, None);
                        let _ = LineTo(mem_dc, rc.right - sc(14.0), cy);
                        let _ = SelectObject(mem_dc, old_p);
                        continue;
                    }
                    if item.is_header {
                        SelectObject(mem_dc, header_font.into());
                        let _ = SetTextColor(mem_dc, COLORREF(0x0017_1414)); // #141417
                        let mut h_rc = RECT {
                            left: sc(14.0),
                            top: item.top_y,
                            right: rc.right - sc(74.0),
                            bottom: item.bottom_y,
                        };
                        let mut w_hdr: Vec<u16> = item.label.encode_utf16().collect();
                        let _ = DrawTextW(
                            mem_dc,
                            &mut w_hdr,
                            &mut h_rc,
                            DT_LEFT | DT_SINGLELINE | DT_VCENTER | DT_NOPREFIX,
                        );
                        if !item.hotkey.is_empty() {
                            SelectObject(mem_dc, hk_font.into());
                            let _ = SetTextColor(mem_dc, COLORREF(0x007A_7171)); // #71717A
                            let mut v_rc = RECT {
                                left: rc.right - sc(80.0),
                                top: item.top_y,
                                right: rc.right - sc(14.0),
                                bottom: item.bottom_y,
                            };
                            let mut w_ver: Vec<u16> = item.hotkey.encode_utf16().collect();
                            let _ = DrawTextW(
                                mem_dc,
                                &mut w_ver,
                                &mut v_rc,
                                DT_RIGHT | DT_SINGLELINE | DT_VCENTER | DT_NOPREFIX,
                            );
                        }
                        continue;
                    }

                    let hovered = state.hovered_idx == Some(idx);
                    if hovered {
                        let (fill_b, border_c) = if item.is_danger {
                            (danger_hover_brush, COLORREF(0x00F2_F2FE))
                        } else {
                            (hover_brush, COLORREF(0x00F6_F4F3))
                        };
                        let h_pen = CreatePen(PS_SOLID, 1, border_c);
                        let old_p = SelectObject(mem_dc, h_pen.into());
                        let old_b = SelectObject(mem_dc, fill_b.into());
                        let _ = RoundRect(
                            mem_dc,
                            pad_x,
                            item.top_y + sc(1.0),
                            rc.right - pad_x,
                            item.bottom_y - sc(1.0),
                            radius,
                            radius,
                        );
                        let _ = SelectObject(mem_dc, old_b);
                        let _ = SelectObject(mem_dc, old_p);
                        let _ = DeleteObject(h_pen.into());
                    }

                    let text_col = if item.is_danger {
                        COLORREF(0x0026_26DC) // #DC2626
                    } else {
                        COLORREF(0x0017_1414) // #141417
                    };
                    let icon_col = if item.is_danger {
                        text_col
                    } else if hovered {
                        COLORREF(0x0017_1414) // #141417
                    } else {
                        COLORREF(0x005B_5252) // #52525B
                    };

                    if !item.icon.is_empty() {
                        SelectObject(mem_dc, icon_font.into());
                        let _ = SetTextColor(mem_dc, icon_col);
                        let mut ic_rc = RECT {
                            left: sc(14.0),
                            top: item.top_y,
                            right: sc(38.0),
                            bottom: item.bottom_y,
                        };
                        let mut w_ic: Vec<u16> = item.icon.encode_utf16().collect();
                        let _ = DrawTextW(
                            mem_dc,
                            &mut w_ic,
                            &mut ic_rc,
                            DT_CENTER | DT_SINGLELINE | DT_VCENTER | DT_NOPREFIX,
                        );
                    }

                    SelectObject(mem_dc, label_font.into());
                    let _ = SetTextColor(mem_dc, text_col);
                    let mut lbl_rc = RECT {
                        left: sc(42.0),
                        top: item.top_y,
                        right: if item.hotkey.is_empty() {
                            rc.right - sc(14.0)
                        } else {
                            rc.right - sc(102.0)
                        },
                        bottom: item.bottom_y,
                    };
                    let mut w_lbl: Vec<u16> = item.label.encode_utf16().collect();
                    let _ = DrawTextW(
                        mem_dc,
                        &mut w_lbl,
                        &mut lbl_rc,
                        DT_LEFT | DT_SINGLELINE | DT_VCENTER | DT_NOPREFIX | DT_END_ELLIPSIS,
                    );

                    if !item.hotkey.is_empty() {
                        SelectObject(mem_dc, hk_font.into());
                        let mut meas = RECT::default();
                        let mut w_hk: Vec<u16> = item.hotkey.encode_utf16().collect();
                        let _ = DrawTextW(
                            mem_dc,
                            &mut w_hk,
                            &mut meas,
                            DT_CALCRECT | DT_SINGLELINE | DT_NOPREFIX,
                        );
                        let pill_w = (meas.right - meas.left + sc(12.0)).max(sc(22.0));
                        let pill_h = sc(20.0);
                        let pill_y = (item.top_y + item.bottom_y - pill_h) / 2;
                        let pill_r = rc.right - sc(14.0);
                        let pill_l = pill_r - pill_w;
                        let pill_c = if hovered {
                            COLORREF(0x00FF_FFFF)
                        } else {
                            COLORREF(0x00F6_F4F4)
                        };
                        let h_pen = CreatePen(PS_SOLID, 1, pill_c);
                        let old_p = SelectObject(mem_dc, h_pen.into());
                        let old_b = SelectObject(
                            mem_dc,
                            if hovered {
                                bg_brush.into()
                            } else {
                                pill_brush.into()
                            },
                        );
                        let _ = RoundRect(
                            mem_dc,
                            pill_l,
                            pill_y,
                            pill_r,
                            pill_y + pill_h,
                            pill_radius,
                            pill_radius,
                        );
                        let _ = SelectObject(mem_dc, old_b);
                        let _ = SelectObject(mem_dc, old_p);
                        let _ = DeleteObject(h_pen.into());

                        let _ = SetTextColor(mem_dc, COLORREF(0x007A_7171)); // #71717A
                        let mut hk_rc = RECT {
                            left: pill_l,
                            top: pill_y,
                            right: pill_r,
                            bottom: pill_y + pill_h,
                        };
                        let _ = DrawTextW(
                            mem_dc,
                            &mut w_hk,
                            &mut hk_rc,
                            DT_CENTER | DT_SINGLELINE | DT_VCENTER | DT_NOPREFIX,
                        );
                    }
                }
                let _ = SelectObject(mem_dc, old_font);
                let _ = DeleteObject(icon_font.into());
                let _ = DeleteObject(label_font.into());
                let _ = DeleteObject(header_font.into());
                let _ = DeleteObject(hk_font.into());
            }

            let _ = BitBlt(hdc, 0, 0, w, h, Some(mem_dc), 0, 0, SRCCOPY);
            let _ = SelectObject(mem_dc, old_bmp);
            let _ = DeleteObject(mem_bmp.into());
            let _ = DeleteDC(mem_dc);

            let _ = DeleteObject(sep_pen.into());
            let _ = DeleteObject(hover_brush.into());
            let _ = DeleteObject(danger_hover_brush.into());
            let _ = DeleteObject(pill_brush.into());
            let _ = DeleteObject(bg_brush.into());
            let _ = EndPaint(hwnd, &ps);
            LRESULT(0)
        }
        WM_DESTROY => {
            let _ = KillTimer(Some(hwnd), 1);
            LRESULT(0)
        }
        WM_NCDESTROY => {
            TRAY_STATE.with(|cell| {
                if let Some(st) = cell.borrow_mut().as_mut() {
                    if st.active_menu_hwnd == Some(hwnd.0 as isize) {
                        st.active_menu_hwnd = None;
                    }
                }
            });
            if !ptr.is_null() {
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
                drop(Box::from_raw(ptr));
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

fn toggle_all_pins_from_state() {
    let hide_all = TRAY_STATE.with(|cell| {
        if let Some(st) = cell.borrow_mut().as_mut() {
            st.pins_hidden = !st.pins_hidden;
            st.pins_hidden
        } else {
            false
        }
    });
    let _ = snip_host::try_toggle_pin_group_via_host(0);
    unsafe {
        let msg = RegisterWindowMessageW(w!("FlashPin_ToggleAllPins"));
        if msg != 0 {
            let _ = PostMessageW(
                Some(HWND_BROADCAST),
                msg,
                WPARAM(if hide_all { 11 } else { 10 }),
                LPARAM(0),
            );
        }
    }
}

fn restore_last_pin_from_tray() {
    if !snip_host::try_restore_last_pin() {
        notify::show_desktop_toast("闪贴 FlashPin", "暂无可恢复的已关闭贴图");
    }
}

fn dispatch_tray_command(cmd: u32) {
    match cmd {
        CMD_SNIP | CMD_RECORD => launch_snip_from_state(false),
        CMD_SNIP_OCR => launch_snip_from_state(true),
        CMD_PIN_CLIP => {
            if let Err(e) = spawn_pin_clipboard_child() {
                eprintln!("Error pinning clipboard content: {e}");
            }
        }
        CMD_TOGGLE_PINS => toggle_all_pins_from_state(),
        CMD_RESTORE_PIN => restore_last_pin_from_tray(),
        CMD_HISTORY => {
            if let Err(e) = spawn_history_child() {
                eprintln!("Error launching history window: {e}");
            }
        }
        CMD_SETTINGS => {
            if let Err(e) = spawn_settings_child(None) {
                eprintln!("Error launching settings window: {e}");
            }
        }
        CMD_CHECK_UPDATE => {
            if let Err(e) = spawn_settings_child(Some("about")) {
                eprintln!("Error launching update settings window: {e}");
            }
        }
        CMD_OPEN_SAVE_DIR => open_save_directory(),
        CMD_EXIT => unsafe { PostQuitMessage(0) },
        _ => {}
    }
}

fn show_tray_menu(hwnd: HWND) {
    let prev_menu = TRAY_STATE.with(|cell| {
        cell.borrow_mut()
            .as_mut()
            .and_then(|st| st.active_menu_hwnd.take())
    });
    if let Some(mraw) = prev_menu {
        let mh = HWND(mraw as *mut c_void);
        if unsafe { IsWindow(Some(mh)).as_bool() } {
            unsafe {
                let _ = DestroyWindow(mh);
            }
        }
    }

    let (snip_lbl, ocr_lbl, pin_lbl, toggle_lbl, rec_lbl, pins_hidden) = TRAY_STATE.with(|cell| {
        cell.borrow()
            .as_ref()
            .map(|st| {
                (
                    st.snip_hotkey_label.clone(),
                    st.ocr_hotkey_label.clone(),
                    st.pin_clip_hotkey_label.clone(),
                    st.toggle_pins_hotkey_label.clone(),
                    st.record_hotkey_label.clone(),
                    st.pins_hidden,
                )
            })
            .unwrap_or((
                "Ctrl+Alt+S".to_string(),
                "Ctrl+Alt+O".to_string(),
                "F3".to_string(),
                "Shift+F3".to_string(),
                "Ctrl+Alt+G".to_string(),
                false,
            ))
    });

    let toggle_text = if pins_hidden {
        "显示全部贴图".to_string()
    } else {
        "隐藏全部贴图".to_string()
    };
    let toggle_icon = if pins_hidden { "\u{E7B3}" } else { "\u{ED1A}" };

    let raw_items: Vec<(u32, &'static str, String, String, bool, bool, bool)> = vec![
        (
            0,
            "",
            "闪贴 FlashPin".into(),
            concat!("v", env!("CARGO_PKG_VERSION")).into(),
            false,
            true,
            false,
        ),
        (0, "", String::new(), String::new(), true, false, false),
        (
            CMD_SNIP,
            "\u{E8C6}",
            "区域截图".into(),
            snip_lbl,
            false,
            false,
            false,
        ),
        (
            CMD_SNIP_OCR,
            "\u{E8C1}",
            "截图并 OCR".into(),
            ocr_lbl,
            false,
            false,
            false,
        ),
        (
            CMD_RECORD,
            "\u{E714}",
            "区域录屏 (GIF/MP4)".into(),
            rec_lbl,
            false,
            false,
            false,
        ),
        (0, "", String::new(), String::new(), true, false, false),
        (
            CMD_PIN_CLIP,
            "\u{E77F}",
            "贴剪贴板内容".into(),
            pin_lbl,
            false,
            false,
            false,
        ),
        (
            CMD_TOGGLE_PINS,
            toggle_icon,
            toggle_text,
            toggle_lbl,
            false,
            false,
            false,
        ),
        (
            CMD_RESTORE_PIN,
            "\u{E7A7}",
            "恢复最近关闭的贴图".into(),
            "Ctrl+Shift+T".into(),
            false,
            false,
            false,
        ),
        (
            CMD_HISTORY,
            "\u{E81C}",
            "截图历史记录...".into(),
            String::new(),
            false,
            false,
            false,
        ),
        (0, "", String::new(), String::new(), true, false, false),
        (
            CMD_SETTINGS,
            "\u{E713}",
            "偏好设置与快捷键...".into(),
            String::new(),
            false,
            false,
            false,
        ),
        (
            CMD_CHECK_UPDATE,
            "\u{E895}",
            "检查更新...".into(),
            String::new(),
            false,
            false,
            false,
        ),
        (
            CMD_OPEN_SAVE_DIR,
            "\u{E8B7}",
            "打开保存目录".into(),
            String::new(),
            false,
            false,
            false,
        ),
        (0, "", String::new(), String::new(), true, false, false),
        (
            CMD_EXIT,
            "\u{E7E8}",
            "退出 闪贴 (FlashPin)".into(),
            String::new(),
            false,
            false,
            true,
        ),
    ];

    unsafe {
        let Ok(hmod) = GetModuleHandleW(None) else {
            return;
        };
        let wc = WNDCLASSW {
            lpfnWndProc: Some(tray_menu_wnd_proc),
            hInstance: hmod.into(),
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            lpszClassName: TRAY_MENU_CLASS,
            ..Default::default()
        };
        let _ = RegisterClassW(&wc);

        let mut pt = POINT::default();
        let _ = GetCursorPos(&mut pt);
        let work = enumerate_monitors()
            .ok()
            .and_then(|list| {
                list.iter()
                    .find(|m| {
                        pt.x >= m.rect.x
                            && pt.x < m.rect.right()
                            && pt.y >= m.rect.y
                            && pt.y < m.rect.bottom()
                    })
                    .or_else(|| list.iter().find(|m| m.is_primary))
                    .or_else(|| list.first())
                    .map(|m| m.work_rect)
            })
            .unwrap_or_else(|| capture::Rect::new(0, 0, 1280, 720));

        let Ok(menu_hwnd) = CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_TOOLWINDOW,
            TRAY_MENU_CLASS,
            w!(""),
            WS_POPUP,
            pt.x,
            pt.y,
            1,
            1,
            Some(hwnd),
            None,
            Some(hmod.into()),
            None,
        ) else {
            return;
        };

        let dpi = GetDpiForWindow(menu_hwnd);
        let scale = if dpi >= 96 { dpi as f32 / 96.0 } else { 1.0 };
        let menu_w = (BASE_MENU_WIDTH as f32 * scale).round() as i32;
        let pad_y = (BASE_MENU_PAD_Y as f32 * scale).round() as i32;
        let header_h = (BASE_MENU_HEADER_H as f32 * scale).round() as i32;
        let item_h = (BASE_MENU_ITEM_H as f32 * scale).round() as i32;
        let sep_h = (BASE_MENU_SEP_H as f32 * scale).round() as i32;

        let mut cur_y = pad_y;
        let mut items = Vec::with_capacity(raw_items.len());
        for (id, icon, label, hotkey, is_sep, is_header, is_danger) in raw_items {
            let h = if is_sep {
                sep_h
            } else if is_header {
                header_h
            } else {
                item_h
            };
            items.push(TrayMenuEntry {
                id,
                icon,
                label,
                hotkey,
                is_sep,
                is_header,
                is_danger,
                top_y: cur_y,
                bottom_y: cur_y + h,
            });
            cur_y += h;
        }
        let total_h = cur_y + pad_y;

        let x =
            pt.x.clamp(work.x + 6, (work.right() - menu_w - 6).max(work.x + 6));
        let y = if pt.y - total_h >= work.y + 6 {
            pt.y - total_h
        } else {
            (pt.y + 4).min((work.bottom() - total_h - 6).max(work.y + 6))
        };

        let state = Box::new(TrayMenuPopupState {
            parent_hwnd: hwnd,
            scale,
            items,
            hovered_idx: None,
        });
        SetWindowLongPtrW(menu_hwnd, GWLP_USERDATA, Box::into_raw(state) as isize);

        let dark_mode: i32 = 0;
        let _ = DwmSetWindowAttribute(
            menu_hwnd,
            DWMWA_USE_IMMERSIVE_DARK_MODE,
            &dark_mode as *const i32 as *const _,
            std::mem::size_of::<i32>() as u32,
        );
        let ncrp = DWMNCRP_ENABLED.0 as u32;
        let _ = DwmSetWindowAttribute(
            menu_hwnd,
            DWMWA_NCRENDERING_POLICY,
            &ncrp as *const u32 as *const _,
            std::mem::size_of::<u32>() as u32,
        );
        let corner_pref: u32 = DWMWCP_ROUND.0 as u32;
        let _ = DwmSetWindowAttribute(
            menu_hwnd,
            DWMWA_WINDOW_CORNER_PREFERENCE,
            &corner_pref as *const u32 as *const _,
            std::mem::size_of::<u32>() as u32,
        );
        let dwm_border = COLORREF(0x00E8_E4E2);
        let _ = DwmSetWindowAttribute(
            menu_hwnd,
            DWMWA_BORDER_COLOR,
            &dwm_border as *const COLORREF as *const _,
            std::mem::size_of::<COLORREF>() as u32,
        );

        let _ = SetWindowPos(
            menu_hwnd,
            Some(HWND_TOPMOST),
            x,
            y,
            menu_w,
            total_h,
            SWP_NOACTIVATE,
        );
        let _ = ShowWindow(menu_hwnd, SW_SHOW);
        let _ = SetForegroundWindow(menu_hwnd);
        let _ = SetTimer(Some(menu_hwnd), 1, 50, None);

        TRAY_STATE.with(|cell| {
            if let Some(st) = cell.borrow_mut().as_mut() {
                st.active_menu_hwnd = Some(menu_hwnd.0 as isize);
            }
        });
    }
}

fn open_save_directory() {
    let dir = TRAY_STATE.with(|cell| {
        cell.borrow()
            .as_ref()
            .map(|st| PathBuf::from(&st.save_dir))
            .unwrap_or_else(crate::default_save_dir)
    });
    let _ = std::fs::create_dir_all(&dir);
    let _ = std::process::Command::new("explorer.exe").arg(&dir).spawn();
}

fn write_wide_tip(dst: &mut [u16; 128], text: &str) {
    dst.fill(0);
    for (slot, code_unit) in dst[..127].iter_mut().zip(text.encode_utf16()) {
        *slot = code_unit;
    }
}

/// Generates a 32x32 anti-aliased squircle-viewfinder-pin tray icon; falls back to `IDI_APPLICATION`.
fn create_tray_icon() -> Result<(HICON, bool)> {
    const W: i32 = 32;
    const H: i32 = 32;
    let rgba = pin_ui::icons::render_app_icon_rgba(W as u32);
    let mut pixels = vec![0u8; (W * H * 4) as usize];
    for (src, dst) in rgba
        .as_chunks::<4>()
        .0
        .iter()
        .zip(pixels.as_chunks_mut::<4>().0.iter_mut())
    {
        let a = src[3] as u16;
        // 32-bit GDI icons expect premultiplied BGRA for clean alpha compositing on light/dark taskbars.
        dst[0] = ((src[2] as u16 * a + 127) / 255) as u8;
        dst[1] = ((src[1] as u16 * a + 127) / 255) as u8;
        dst[2] = ((src[0] as u16 * a + 127) / 255) as u8;
        dst[3] = src[3];
    }

    let mask_bytes = vec![0u8; ((W / 8) * H) as usize];
    unsafe {
        let color_bmp: HBITMAP = CreateBitmap(W, H, 1, 32, Some(pixels.as_ptr() as *const c_void));
        let mask_bmp: HBITMAP =
            CreateBitmap(W, H, 1, 1, Some(mask_bytes.as_ptr() as *const c_void));

        let info = ICONINFO {
            fIcon: true.into(),
            xHotspot: 0,
            yHotspot: 0,
            hbmMask: mask_bmp,
            hbmColor: color_bmp,
        };
        let res = CreateIconIndirect(&info);
        if !color_bmp.is_invalid() {
            let _ = DeleteObject(color_bmp.into());
        }
        if !mask_bmp.is_invalid() {
            let _ = DeleteObject(mask_bmp.into());
        }

        match res {
            Ok(icon) if !icon.is_invalid() => Ok((icon, true)),
            _ => {
                let fallback = LoadIconW(None, IDI_APPLICATION)?;
                Ok((fallback, false))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn bundled_ico_resource_has_valid_multi_size_directory() {
        let ico = include_bytes!("../assets/flashpin.ico");
        assert!(ico.len() > 64);
        assert_eq!(&ico[0..4], &[0, 0, 1, 0]);
        let count = u16::from_le_bytes([ico[4], ico[5]]);
        assert_eq!(count, 7);
    }
}
