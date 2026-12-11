use serde::{Deserialize, Serialize};
use windows::core::{Interface, BOOL};
use windows::Win32::Devices::Display::{
    DisplayConfigGetDeviceInfo, GetDisplayConfigBufferSizes, QueryDisplayConfig,
    DISPLAYCONFIG_DEVICE_INFO_GET_ADVANCED_COLOR_INFO,
    DISPLAYCONFIG_DEVICE_INFO_GET_SDR_WHITE_LEVEL, DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME,
    DISPLAYCONFIG_DEVICE_INFO_HEADER, DISPLAYCONFIG_GET_ADVANCED_COLOR_INFO,
    DISPLAYCONFIG_MODE_INFO, DISPLAYCONFIG_PATH_INFO, DISPLAYCONFIG_SDR_WHITE_LEVEL,
    DISPLAYCONFIG_SOURCE_DEVICE_NAME, QDC_ONLY_ACTIVE_PATHS,
};
use windows::Win32::Foundation::{LPARAM, RECT};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020, DXGI_COLOR_SPACE_RGB_STUDIO_G2084_NONE_P2020,
    DXGI_MODE_ROTATION_IDENTITY, DXGI_MODE_ROTATION_ROTATE180, DXGI_MODE_ROTATION_ROTATE270,
    DXGI_MODE_ROTATION_ROTATE90,
};
use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory1, IDXGIAdapter1, IDXGIFactory1, IDXGIOutput, IDXGIOutput6,
    DXGI_ERROR_NOT_FOUND,
};
use windows::Win32::Graphics::Gdi::{
    EnumDisplayMonitors, GetMonitorInfoW, HDC, HMONITOR, MONITORINFOEXW,
};

use crate::{Rect, Result};

const MONITORINFOF_PRIMARY: u32 = 1;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MonitorInfo {
    pub hmonitor_raw: isize,
    pub device_name: String,
    pub friendly_name: String,
    pub rect: Rect,
    pub work_rect: Rect,
    pub is_primary: bool,
    pub hdr_enabled: bool,
    pub sdr_white_nits: u32,
    pub rotation_deg: u32,
}

fn utf16_z_to_string(slice: &[u16]) -> String {
    let end = slice.iter().position(|&c| c == 0).unwrap_or(slice.len());
    String::from_utf16_lossy(&slice[..end])
}

/// Enumerates active monitors combining `EnumDisplayMonitors`, `QueryDisplayConfig` (HDR/white level),
/// and `DXGI` (`IDXGIOutput6::GetDesc1` rotation & color space).
pub fn enumerate_monitors() -> Result<Vec<MonitorInfo>> {
    let mut monitors: Vec<MonitorInfo> = Vec::new();
    let ptr = &mut monitors as *mut Vec<MonitorInfo>;

    unsafe extern "system" fn enum_proc(
        hmon: HMONITOR,
        _hdc: HDC,
        _lprc: *mut RECT,
        lparam: LPARAM,
    ) -> BOOL {
        let list = &mut *(lparam.0 as *mut Vec<MonitorInfo>);
        let mut mi = MONITORINFOEXW::default();
        mi.monitorInfo.cbSize = std::mem::size_of::<MONITORINFOEXW>() as u32;
        if GetMonitorInfoW(hmon, &mut mi.monitorInfo).as_bool() {
            let r = mi.monitorInfo.rcMonitor;
            let w = mi.monitorInfo.rcWork;
            list.push(MonitorInfo {
                hmonitor_raw: hmon.0 as isize,
                device_name: utf16_z_to_string(&mi.szDevice),
                friendly_name: String::new(),
                rect: Rect::new(r.left, r.top, r.right - r.left, r.bottom - r.top),
                work_rect: Rect::new(w.left, w.top, w.right - w.left, w.bottom - w.top),
                is_primary: (mi.monitorInfo.dwFlags & MONITORINFOF_PRIMARY) != 0,
                hdr_enabled: false,
                sdr_white_nits: 80,
                rotation_deg: 0,
            });
        }
        BOOL(1)
    }

    unsafe {
        let _ = EnumDisplayMonitors(None, None, Some(enum_proc), LPARAM(ptr as isize));
    }

    enrich_display_config(&mut monitors);
    enrich_dxgi(&mut monitors);

    Ok(monitors)
}

fn enrich_display_config(monitors: &mut [MonitorInfo]) {
    unsafe {
        let mut num_paths = 0u32;
        let mut num_modes = 0u32;
        if GetDisplayConfigBufferSizes(QDC_ONLY_ACTIVE_PATHS, &mut num_paths, &mut num_modes)
            .is_err()
        {
            return;
        }
        let mut paths = vec![DISPLAYCONFIG_PATH_INFO::default(); num_paths as usize];
        let mut modes = vec![DISPLAYCONFIG_MODE_INFO::default(); num_modes as usize];
        if QueryDisplayConfig(
            QDC_ONLY_ACTIVE_PATHS,
            &mut num_paths,
            paths.as_mut_ptr(),
            &mut num_modes,
            modes.as_mut_ptr(),
            None,
        )
        .is_err()
        {
            return;
        }

        for path in &paths[..num_paths as usize] {
            let mut src_name = DISPLAYCONFIG_SOURCE_DEVICE_NAME {
                header: DISPLAYCONFIG_DEVICE_INFO_HEADER {
                    r#type: DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME,
                    size: std::mem::size_of::<DISPLAYCONFIG_SOURCE_DEVICE_NAME>() as u32,
                    adapterId: path.sourceInfo.adapterId,
                    id: path.sourceInfo.id,
                },
                ..Default::default()
            };
            if DisplayConfigGetDeviceInfo(&mut src_name.header) != 0 {
                continue;
            }
            let dev = utf16_z_to_string(&src_name.viewGdiDeviceName);
            let Some(mon) = monitors.iter_mut().find(|m| m.device_name == dev) else {
                continue;
            };

            let mut color_info = DISPLAYCONFIG_GET_ADVANCED_COLOR_INFO {
                header: DISPLAYCONFIG_DEVICE_INFO_HEADER {
                    r#type: DISPLAYCONFIG_DEVICE_INFO_GET_ADVANCED_COLOR_INFO,
                    size: std::mem::size_of::<DISPLAYCONFIG_GET_ADVANCED_COLOR_INFO>() as u32,
                    adapterId: path.targetInfo.adapterId,
                    id: path.targetInfo.id,
                },
                ..Default::default()
            };
            if DisplayConfigGetDeviceInfo(&mut color_info.header) == 0 {
                let flags = color_info.Anonymous.value;
                // bit 0 = advancedColorSupported, bit 1 = advancedColorEnabled
                if (flags & 1) != 0 && (flags & 2) != 0 {
                    mon.hdr_enabled = true;
                    let mut white = DISPLAYCONFIG_SDR_WHITE_LEVEL {
                        header: DISPLAYCONFIG_DEVICE_INFO_HEADER {
                            r#type: DISPLAYCONFIG_DEVICE_INFO_GET_SDR_WHITE_LEVEL,
                            size: std::mem::size_of::<DISPLAYCONFIG_SDR_WHITE_LEVEL>() as u32,
                            adapterId: path.targetInfo.adapterId,
                            id: path.targetInfo.id,
                        },
                        ..Default::default()
                    };
                    if DisplayConfigGetDeviceInfo(&mut white.header) == 0 {
                        mon.sdr_white_nits =
                            (((white.SDRWhiteLevel as f32) / 1000.0) * 80.0).round() as u32;
                    }
                }
            }
        }
    }
}

fn enrich_dxgi(monitors: &mut [MonitorInfo]) {
    unsafe {
        let Ok(factory): windows::core::Result<IDXGIFactory1> = CreateDXGIFactory1() else {
            return;
        };

        let mut adapter_idx = 0u32;
        loop {
            let adapter: IDXGIAdapter1 = match factory.EnumAdapters1(adapter_idx) {
                Ok(a) => a,
                Err(e) if e.code() == DXGI_ERROR_NOT_FOUND => break,
                Err(_) => break,
            };
            adapter_idx += 1;

            let mut out_idx = 0u32;
            loop {
                let output: IDXGIOutput = match adapter.EnumOutputs(out_idx) {
                    Ok(o) => o,
                    Err(e) if e.code() == DXGI_ERROR_NOT_FOUND => break,
                    Err(_) => break,
                };
                out_idx += 1;

                let Ok(output6) = output.cast::<IDXGIOutput6>() else {
                    continue;
                };
                let Ok(desc) = output6.GetDesc1() else {
                    continue;
                };

                let hmon_raw = desc.Monitor.0 as isize;
                let Some(mon) = monitors.iter_mut().find(|m| m.hmonitor_raw == hmon_raw) else {
                    continue;
                };

                mon.friendly_name = utf16_z_to_string(&desc.DeviceName);
                if desc.ColorSpace == DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020
                    || desc.ColorSpace == DXGI_COLOR_SPACE_RGB_STUDIO_G2084_NONE_P2020
                {
                    mon.hdr_enabled = true;
                }
                mon.rotation_deg = match desc.Rotation {
                    r if r == DXGI_MODE_ROTATION_IDENTITY => 0,
                    r if r == DXGI_MODE_ROTATION_ROTATE90 => 90,
                    r if r == DXGI_MODE_ROTATION_ROTATE180 => 180,
                    r if r == DXGI_MODE_ROTATION_ROTATE270 => 270,
                    _ => 0,
                };
            }
        }
    }
}
