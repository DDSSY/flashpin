pub mod audio;
pub mod cursor;
pub mod gdi;
pub mod geometry;
pub mod gif_rec;
pub mod gpu_nv12;
pub mod hdr_shader;
pub mod image_buf;
pub mod monitor;
pub mod mp4_rec;
pub mod stitch;
pub mod wgc;

pub use audio::{AudioCaptureConfig, AudioMixerCapture, AUDIO_CHANNELS, AUDIO_SAMPLE_RATE};
pub use cursor::{composite_system_cursor, draw_click_ripple, draw_keystroke_hud};
pub use geometry::{
    clamp_rect_to_desktop, physical_to_monitor_local, rotated_dimensions, Point, Rect,
    VirtualDesktop,
};
pub use gif_rec::GifRecorder;
pub use gpu_nv12::{GpuNv12Converter, Nv12Frame};
pub use image_buf::{tonemap_rgba16f_to_bgra8, CapturedImage};
pub use monitor::{enumerate_monitors, MonitorInfo};
pub use mp4_rec::{mp4_target_dimensions, Mp4AudioOptions, Mp4Recorder};
pub use stitch::{ScrollDirection, ScrollStitcher, StitchOutcome};
pub use wgc::{
    start_monitor_stream, start_monitor_stream_nv12, warm_wgc_worker, StreamFramePayload,
    WgcStreamSession,
};

use thiserror::Error;

/// Capture backend selection.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CaptureBackend {
    /// Try WGC for single-monitor captures; automatically fall back to GDI for multi-monitor or unsupported environments.
    #[default]
    Auto,
    /// Windows Graphics Capture (D3D11 + WinRT).
    Wgc,
    /// Win32 GDI BitBlt (reliable across multi-monitor virtual desktop including negative coordinates).
    Gdi,
}

#[derive(Debug, Error)]
pub enum CaptureError {
    #[error("invalid capture rectangle: {0:?}")]
    InvalidRect(Rect),
    #[error("monitor not found for rect: {0:?}")]
    MonitorNotFound(Rect),
    #[error("capture timed out after {0} ms")]
    Timeout(u64),
    #[error("windows API error: {0}")]
    Windows(#[from] windows::core::Error),
    #[error("image codec error: {0}")]
    Image(#[from] image::ImageError),
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
    #[error("{0}")]
    Other(String),
}

pub type Result<T> = std::result::Result<T, CaptureError>;

/// Captures a virtual-desktop rectangle using the requested backend.
pub fn capture_rect(rect: Rect, backend: CaptureBackend) -> Result<CapturedImage> {
    if !rect.is_valid() {
        return Err(CaptureError::InvalidRect(rect));
    }

    match backend {
        CaptureBackend::Gdi => gdi::capture_rect_gdi(rect),
        CaptureBackend::Wgc => capture_rect_wgc_or_compose(rect),
        CaptureBackend::Auto => {
            capture_rect_wgc_or_compose(rect).or_else(|_| gdi::capture_rect_gdi(rect))
        }
    }
}

/// Captures the entire virtual desktop across all active monitors.
pub fn capture_virtual_desktop(backend: CaptureBackend) -> Result<CapturedImage> {
    capture_virtual_desktop_with_options(backend, false)
}

/// Captures the entire virtual desktop, optionally compositing the live system cursor.
pub fn capture_virtual_desktop_with_options(
    backend: CaptureBackend,
    include_cursor: bool,
) -> Result<CapturedImage> {
    let (img, _) = capture_virtual_desktop_fast(backend, include_cursor)?;
    Ok(img)
}

/// Fast virtual-desktop capture that enumerates monitors once and takes direct GDI `BitBlt`
/// when all displays are SDR (avoiding per-capture WGC session initialization overhead), while
/// preserving WGC FP16 HDR tone-mapping whenever any monitor has HDR enabled.
pub fn capture_virtual_desktop_fast(
    backend: CaptureBackend,
    include_cursor: bool,
) -> Result<(CapturedImage, Rect)> {
    let monitors = enumerate_monitors()?;
    let any_hdr = monitors.iter().any(|m| m.hdr_enabled);
    let desktop = VirtualDesktop::from_monitors(monitors.clone());
    let whole = desktop
        .whole_rect()
        .ok_or_else(|| CaptureError::Other("no active monitors detected".into()))?;

    let mut img = match backend {
        CaptureBackend::Gdi => gdi::capture_rect_gdi(whole)?,
        CaptureBackend::Wgc => capture_rect_wgc_with_monitors(whole, &monitors)?,
        CaptureBackend::Auto => {
            if any_hdr {
                capture_rect_wgc_with_monitors(whole, &monitors)
                    .or_else(|_| gdi::capture_rect_gdi(whole))?
            } else {
                gdi::capture_rect_gdi(whole)
                    .or_else(|_| capture_rect_wgc_with_monitors(whole, &monitors))?
            }
        }
    };
    if include_cursor {
        composite_system_cursor(&mut img, Point::new(whole.x, whole.y));
    }
    Ok((img, whole))
}

fn capture_rect_wgc_or_compose(rect: Rect) -> Result<CapturedImage> {
    let monitors = enumerate_monitors()?;
    capture_rect_wgc_with_monitors(rect, &monitors)
}

fn capture_rect_wgc_with_monitors(rect: Rect, monitors: &[MonitorInfo]) -> Result<CapturedImage> {
    if monitors.is_empty() {
        return Err(CaptureError::Other("no active monitors detected".into()));
    }

    // Fast path: rect fits completely inside a single monitor -> WGC single monitor + crop.
    if let Some(mon) = monitors.iter().find(|m| m.rect.contains_rect(rect)) {
        let hdr_nits = mon.hdr_enabled.then_some(mon.sdr_white_nits.max(80) as f32);
        let full = wgc::capture_monitor_wgc_ex(mon.hmonitor_raw, 3000, hdr_nits)?;
        let local = Rect::new(
            rect.x - mon.rect.x,
            rect.y - mon.rect.y,
            rect.width,
            rect.height,
        );
        return full.crop(local);
    }

    // Multi-monitor spanning path: stitch intersecting monitors onto a black canvas.
    let mut canvas =
        CapturedImage::new_filled(rect.width as u32, rect.height as u32, [0, 0, 0, 255])?;
    let mut any = false;
    for mon in monitors {
        if let Some(inter) = mon.rect.intersect(rect) {
            let hdr_nits = mon.hdr_enabled.then_some(mon.sdr_white_nits.max(80) as f32);
            let full = wgc::capture_monitor_wgc_ex(mon.hmonitor_raw, 3000, hdr_nits)?;
            let src_local = Rect::new(
                inter.x - mon.rect.x,
                inter.y - mon.rect.y,
                inter.width,
                inter.height,
            );
            let sub = full.crop(src_local)?;
            canvas.blit_at(&sub, inter.x - rect.x, inter.y - rect.y);
            any = true;
        }
    }

    if !any {
        return Err(CaptureError::MonitorNotFound(rect));
    }
    Ok(canvas)
}
