use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Mutex, OnceLock};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use windows::core::{factory, Interface};
use windows::Foundation::TypedEventHandler;
use windows::Graphics::Capture::{
    Direct3D11CaptureFramePool, GraphicsCaptureDirtyRegionMode, GraphicsCaptureItem,
    GraphicsCaptureSession,
};
use windows::Graphics::DirectX::Direct3D11::IDirect3DDevice;
use windows::Graphics::DirectX::DirectXPixelFormat;
use windows::Win32::Foundation::{HMODULE, RPC_E_CHANGED_MODE};
use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_11_0;
use windows::Win32::Graphics::Direct3D11::{
    D3D11CreateDevice, ID3D11Asynchronous, ID3D11Device, ID3D11DeviceContext, ID3D11Query,
    ID3D11Texture2D, D3D11_BIND_RENDER_TARGET, D3D11_BOX, D3D11_CPU_ACCESS_READ,
    D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_MAPPED_SUBRESOURCE, D3D11_MAP_FLAG_DO_NOT_WAIT,
    D3D11_MAP_READ, D3D11_QUERY_DESC, D3D11_QUERY_EVENT, D3D11_SDK_VERSION, D3D11_TEXTURE2D_DESC,
    D3D11_USAGE_DEFAULT, D3D11_USAGE_STAGING,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_R16G16B16A16_FLOAT, DXGI_SAMPLE_DESC,
};
use windows::Win32::Graphics::Dxgi::IDXGIDevice;
use windows::Win32::Graphics::Gdi::HMONITOR;
use windows::Win32::System::Com::{CoInitializeEx, COINIT_MULTITHREADED};
use windows::Win32::System::WinRT::Direct3D11::{
    CreateDirect3D11DeviceFromDXGIDevice, IDirect3DDxgiInterfaceAccess,
};
use windows::Win32::System::WinRT::Graphics::Capture::IGraphicsCaptureItemInterop;

use crate::hdr_shader::HdrGpuProcessor;
use crate::image_buf::tonemap_rgba16f_to_bgra8;
use crate::{CaptureError, CapturedImage, Rect, Result};

enum WgcCommand {
    WarmUp,
    Capture(WgcJob),
}

struct WgcJob {
    hmonitor_raw: isize,
    timeout_ms: u64,
    hdr_white_nits: Option<f32>,
    reply: mpsc::SyncSender<Result<CapturedImage>>,
}

struct StagingSlot {
    width: u32,
    height: u32,
    fmt_raw: u32,
    tex: ID3D11Texture2D,
    query: ID3D11Query,
}

struct PersistentD3D {
    d3d_device: ID3D11Device,
    d3d_context: ID3D11DeviceContext,
    winrt_device: IDirect3DDevice,
    interop: IGraphicsCaptureItemInterop,
    staging_ring: [Option<StagingSlot>; 3],
    ring_cursor: usize,
    hdr_gpu: Option<HdrGpuProcessor>,
}

static WGC_WORKER: OnceLock<mpsc::Sender<WgcCommand>> = OnceLock::new();

fn wgc_sender() -> &'static mpsc::Sender<WgcCommand> {
    WGC_WORKER.get_or_init(|| {
        let (tx, rx) = mpsc::channel::<WgcCommand>();
        std::thread::Builder::new()
            .name("flashpin-wgc-mta".into())
            .spawn(move || unsafe {
                let hr = CoInitializeEx(None, COINIT_MULTITHREADED);
                if hr.is_err() && hr != RPC_E_CHANGED_MODE {
                    for cmd in rx {
                        if let WgcCommand::Capture(job) = cmd {
                            let _ = job.reply.send(Err(CaptureError::Other(format!(
                                "WGC CoInitializeEx failed: {hr:?}"
                            ))));
                        }
                    }
                    return;
                }

                let mut ctx_cache: Option<PersistentD3D> = None;
                for cmd in rx {
                    match cmd {
                        WgcCommand::WarmUp => {
                            if ctx_cache.is_none() {
                                ctx_cache = PersistentD3D::create().ok();
                            }
                        }
                        WgcCommand::Capture(job) => {
                            let mut res = run_job(&mut ctx_cache, &job);
                            if res.is_err() && ctx_cache.is_some() {
                                // Device loss / GPU reset recovery: drop cached device and retry once cleanly.
                                ctx_cache = None;
                                res = run_job(&mut ctx_cache, &job);
                            }
                            let _ = job.reply.send(res);
                        }
                    }
                }
            })
            .expect("spawn WGC MTA capture worker");
        tx
    })
}

/// Pre-initializes the persistent WGC D3D11/WinRT worker thread in the background so the
/// first capture pays no device/shader creation cost.
pub fn warm_wgc_worker() {
    let _ = wgc_sender().send(WgcCommand::WarmUp);
}

unsafe fn run_job(ctx_cache: &mut Option<PersistentD3D>, job: &WgcJob) -> Result<CapturedImage> {
    if ctx_cache.is_none() {
        *ctx_cache = Some(PersistentD3D::create()?);
    }
    let state = ctx_cache.as_mut().unwrap();
    if let Some(white_nits) = job.hdr_white_nits {
        if let Ok(img) = state.capture_monitor(
            job.hmonitor_raw,
            job.timeout_ms,
            DirectXPixelFormat::R16G16B16A16Float,
            Some(white_nits),
        ) {
            return Ok(img);
        }
    }
    state.capture_monitor(
        job.hmonitor_raw,
        job.timeout_ms,
        DirectXPixelFormat::B8G8R8A8UIntNormalized,
        None,
    )
}

impl PersistentD3D {
    unsafe fn create() -> Result<Self> {
        let mut d3d_device: Option<ID3D11Device> = None;
        let mut d3d_context: Option<ID3D11DeviceContext> = None;
        D3D11CreateDevice(
            None,
            windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_HARDWARE,
            HMODULE::default(),
            D3D11_CREATE_DEVICE_BGRA_SUPPORT,
            Some(&[D3D_FEATURE_LEVEL_11_0]),
            D3D11_SDK_VERSION,
            Some(&mut d3d_device),
            None,
            Some(&mut d3d_context),
        )?;

        let d3d_device = d3d_device
            .ok_or_else(|| CaptureError::Other("D3D11CreateDevice returned null device".into()))?;
        let d3d_context = d3d_context
            .ok_or_else(|| CaptureError::Other("D3D11CreateDevice returned null context".into()))?;

        let dxgi_device: IDXGIDevice = d3d_device.cast()?;
        let inspectable = CreateDirect3D11DeviceFromDXGIDevice(&dxgi_device)?;
        let winrt_device: IDirect3DDevice = inspectable.cast()?;
        let interop = factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>()?;
        let hdr_gpu = HdrGpuProcessor::new(&d3d_device).ok();

        Ok(Self {
            d3d_device,
            d3d_context,
            winrt_device,
            interop,
            staging_ring: [None, None, None],
            ring_cursor: 0,
            hdr_gpu,
        })
    }

    unsafe fn next_staging_slot(
        &mut self,
        width: u32,
        height: u32,
        format: windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT,
    ) -> Result<(ID3D11Texture2D, ID3D11Query)> {
        let idx = self.ring_cursor;
        self.ring_cursor = (self.ring_cursor + 1) % self.staging_ring.len();
        let fmt_raw = format.0 as u32;
        let match_ok = self.staging_ring[idx]
            .as_ref()
            .is_some_and(|s| s.width == width && s.height == height && s.fmt_raw == fmt_raw);

        if !match_ok {
            let desc = D3D11_TEXTURE2D_DESC {
                Width: width,
                Height: height,
                MipLevels: 1,
                ArraySize: 1,
                Format: format,
                SampleDesc: DXGI_SAMPLE_DESC {
                    Count: 1,
                    Quality: 0,
                },
                Usage: D3D11_USAGE_STAGING,
                BindFlags: 0,
                CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
                MiscFlags: 0,
            };
            let mut staging: Option<ID3D11Texture2D> = None;
            self.d3d_device
                .CreateTexture2D(&desc, None, Some(&mut staging))?;
            let tex = staging
                .ok_or_else(|| CaptureError::Other("CreateTexture2D staging failed".into()))?;

            let qdesc = D3D11_QUERY_DESC {
                Query: D3D11_QUERY_EVENT,
                MiscFlags: 0,
            };
            let mut query: Option<ID3D11Query> = None;
            self.d3d_device.CreateQuery(&qdesc, Some(&mut query))?;
            let query =
                query.ok_or_else(|| CaptureError::Other("CreateQuery event failed".into()))?;

            self.staging_ring[idx] = Some(StagingSlot {
                width,
                height,
                fmt_raw,
                tex,
                query,
            });
        }

        let slot = self.staging_ring[idx].as_ref().unwrap();
        Ok((slot.tex.clone(), slot.query.clone()))
    }

    unsafe fn map_with_do_not_wait(
        &self,
        staging: &ID3D11Texture2D,
    ) -> Result<D3D11_MAPPED_SUBRESOURCE> {
        let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
        if self
            .d3d_context
            .Map(
                staging,
                0,
                D3D11_MAP_READ,
                D3D11_MAP_FLAG_DO_NOT_WAIT.0 as u32,
                Some(&mut mapped),
            )
            .is_ok()
        {
            return Ok(mapped);
        }
        self.d3d_context
            .Map(staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))?;
        Ok(mapped)
    }

    unsafe fn capture_monitor(
        &mut self,
        hmonitor_raw: isize,
        timeout_ms: u64,
        pixel_format: DirectXPixelFormat,
        hdr_white_nits: Option<f32>,
    ) -> Result<CapturedImage> {
        let item: GraphicsCaptureItem = self
            .interop
            .CreateForMonitor(HMONITOR(hmonitor_raw as *mut _))?;
        let size = item.Size()?;
        if size.Width <= 0 || size.Height <= 0 {
            return Err(CaptureError::Other(format!(
                "invalid WGC GraphicsCaptureItem size: {}x{}",
                size.Width, size.Height
            )));
        }

        let frame_pool = Direct3D11CaptureFramePool::CreateFreeThreaded(
            &self.winrt_device,
            pixel_format,
            1,
            size,
        )?;
        let session: GraphicsCaptureSession = frame_pool.CreateCaptureSession(&item)?;
        let _ = session.SetIsCursorCaptureEnabled(false);
        let _ = session.SetIsBorderRequired(false);

        let (tx, rx) = mpsc::sync_channel(1);
        let token = frame_pool.FrameArrived(&TypedEventHandler::<
            Direct3D11CaptureFramePool,
            windows::core::IInspectable,
        >::new(move |pool, _| {
            if let Some(pool) = &*pool {
                if let Ok(frame) = pool.TryGetNextFrame() {
                    let _ = tx.try_send(frame);
                }
            }
            Ok(())
        }))?;

        session.StartCapture()?;
        let frame_res = rx.recv_timeout(Duration::from_millis(timeout_ms));
        let _ = frame_pool.RemoveFrameArrived(token);

        let frame = match frame_res {
            Ok(f) => f,
            Err(_) => {
                let _ = session.Close();
                let _ = frame_pool.Close();
                return Err(CaptureError::Timeout(timeout_ms));
            }
        };

        let surface = frame.Surface()?;
        let dxgi_access: IDirect3DDxgiInterfaceAccess = surface.cast()?;
        let src_tex: ID3D11Texture2D = dxgi_access.GetInterface()?;

        let mut desc = D3D11_TEXTURE2D_DESC::default();
        src_tex.GetDesc(&mut desc);

        // GPU HDR->SDR shader path when available, falling back seamlessly to CPU tonemap.
        let mut gpu_bgra_tex: Option<ID3D11Texture2D> = None;
        if desc.Format == DXGI_FORMAT_R16G16B16A16_FLOAT {
            if let Some(ref mut hdr) = self.hdr_gpu {
                if let Ok(rt) = hdr.process_to_bgra8(
                    &self.d3d_device,
                    &self.d3d_context,
                    &src_tex,
                    desc.Width,
                    desc.Height,
                    hdr_white_nits.unwrap_or(80.0),
                    0,
                ) {
                    gpu_bgra_tex = Some(rt);
                }
            }
        }

        let (copy_src, copy_fmt) = if let Some(ref rt) = gpu_bgra_tex {
            (rt.clone(), DXGI_FORMAT_B8G8R8A8_UNORM)
        } else {
            (src_tex.clone(), desc.Format)
        };

        let (staging, query) = self.next_staging_slot(desc.Width, desc.Height, copy_fmt)?;
        self.d3d_context.CopyResource(&staging, &copy_src);
        let async_q: ID3D11Asynchronous = query.cast()?;
        self.d3d_context.End(&async_q);

        let mapped = self.map_with_do_not_wait(&staging)?;
        let width = desc.Width as usize;
        let height = desc.Height as usize;
        let src_ptr = mapped.pData as *const u8;
        let pitch = mapped.RowPitch as usize;

        let bgra = if copy_fmt == DXGI_FORMAT_R16G16B16A16_FLOAT {
            let total_src = pitch.saturating_mul(height);
            let raw_slice = std::slice::from_raw_parts(src_ptr, total_src);
            tonemap_rgba16f_to_bgra8(
                raw_slice,
                pitch,
                desc.Width,
                desc.Height,
                hdr_white_nits.unwrap_or(80.0),
            )
        } else {
            let row_bytes = width * 4;
            let mut buf = vec![0u8; row_bytes * height];
            for row in 0..height {
                let src_slice = std::slice::from_raw_parts(src_ptr.add(row * pitch), row_bytes);
                buf[row * row_bytes..(row + 1) * row_bytes].copy_from_slice(src_slice);
            }
            buf
        };

        self.d3d_context.Unmap(&staging, 0);
        let _ = frame.Close();
        let _ = session.Close();
        let _ = frame_pool.Close();

        CapturedImage::new(desc.Width, desc.Height, bgra)
    }
}

/// Captures a single full monitor snapshot via a reusable WGC + D3D11 3-slot staging ring worker,
/// using GPU HLSL HDR->SDR tonemapping when `hdr_white_nits` is provided (with CPU fallback).
pub fn capture_monitor_wgc_ex(
    hmonitor_raw: isize,
    timeout_ms: u64,
    hdr_white_nits: Option<f32>,
) -> Result<CapturedImage> {
    let (reply_tx, reply_rx) = mpsc::sync_channel(1);
    wgc_sender()
        .send(WgcCommand::Capture(WgcJob {
            hmonitor_raw,
            timeout_ms,
            hdr_white_nits,
            reply: reply_tx,
        }))
        .map_err(|_| CaptureError::Other("WGC worker channel closed".into()))?;
    reply_rx
        .recv()
        .map_err(|_| CaptureError::Other("WGC capture worker did not reply".into()))?
}

/// Captures a single full monitor snapshot in SDR (`B8G8R8A8`) via WGC.
pub fn capture_monitor_wgc(hmonitor_raw: isize, timeout_ms: u64) -> Result<CapturedImage> {
    capture_monitor_wgc_ex(hmonitor_raw, timeout_ms, None)
}

/// Zero-copy frame emitted by [`WgcStreamSession`].
#[derive(Clone)]
pub enum StreamFramePayload {
    /// CPU-readable BGRA8 image (used when software overlays or GIF recording are active).
    Bgra(Arc<CapturedImage>),
    /// GPU-converted tightly-packed NV12 frame (62.5% smaller PCIe readback, zero CPU color convert).
    Nv12(Arc<crate::Nv12Frame>),
}

type SharedStreamFrame = Arc<Mutex<Option<(u64, StreamFramePayload)>>>;

/// Continuous `FrameArrived`-driven WGC monitor capture stream with `DirtyRegions` incremental copy
/// and direct GPU cropping / optional `ID3D11VideoProcessor` BGRA->NV12 conversion.
pub struct WgcStreamSession {
    latest: SharedStreamFrame,
    want_nv12: Arc<AtomicBool>,
    stop: Arc<AtomicBool>,
    wake_tx: mpsc::SyncSender<()>,
    worker: Option<JoinHandle<()>>,
}

impl WgcStreamSession {
    /// Switches dynamically between GPU `NV12` direct output and CPU `BGRA8` overlay output.
    pub fn set_prefer_gpu_nv12(&self, enabled: bool) {
        self.want_nv12.store(enabled, Ordering::Release);
    }

    /// Returns the most recent zero-copy stream payload (`Nv12` or `Bgra`) and sequence number.
    pub fn latest_payload(&self) -> Option<(u64, StreamFramePayload)> {
        self.latest
            .lock()
            .ok()
            .and_then(|g| g.as_ref().map(|(seq, p)| (*seq, p.clone())))
    }

    /// Returns a zero-copy `Arc` handle and monotonic sequence number for the most recent BGRA frame.
    pub fn latest_frame_arc(&self) -> Option<(u64, Arc<CapturedImage>)> {
        self.latest.lock().ok().and_then(|g| match g.as_ref() {
            Some((seq, StreamFramePayload::Bgra(img))) => Some((*seq, Arc::clone(img))),
            _ => None,
        })
    }

    /// Returns a cloned copy of the most recent cropped `CapturedImage`.
    pub fn latest_frame(&self) -> Option<CapturedImage> {
        self.latest_frame_arc().map(|(_, img)| (*img).clone())
    }

    /// Signals the background WGC capture session to stop and closes its WinRT resources cleanly.
    pub fn stop(mut self) {
        self.stop.store(true, Ordering::SeqCst);
        let _ = self.wake_tx.try_send(());
        if let Some(handle) = self.worker.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for WgcStreamSession {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        let _ = self.wake_tx.try_send(());
        if let Some(handle) = self.worker.take() {
            let _ = handle.join();
        }
    }
}

/// Starts an event-driven WGC capture stream for the monitor owning `crop_rect`.
pub fn start_monitor_stream(
    hmonitor_raw: isize,
    monitor_rect: Rect,
    crop_rect: Rect,
    hdr_white_nits: Option<f32>,
) -> Result<WgcStreamSession> {
    start_monitor_stream_nv12(
        hmonitor_raw,
        monitor_rect,
        crop_rect,
        hdr_white_nits,
        None,
        false,
    )
}

/// Starts an event-driven WGC capture stream with optional GPU `ID3D11VideoProcessor`
/// `BGRA8 -> NV12` conversion and scaling targeting `nv12_target_size`.
pub fn start_monitor_stream_nv12(
    hmonitor_raw: isize,
    monitor_rect: Rect,
    crop_rect: Rect,
    hdr_white_nits: Option<f32>,
    nv12_target_size: Option<(u32, u32)>,
    initial_prefer_nv12: bool,
) -> Result<WgcStreamSession> {
    if !crop_rect.is_valid() || !monitor_rect.contains_rect(crop_rect) {
        return Err(CaptureError::InvalidRect(crop_rect));
    }

    let local_crop = Rect::new(
        crop_rect.x - monitor_rect.x,
        crop_rect.y - monitor_rect.y,
        crop_rect.width,
        crop_rect.height,
    );

    let latest = Arc::new(Mutex::new(None));
    let latest_bg = Arc::clone(&latest);
    let want_nv12 = Arc::new(AtomicBool::new(
        initial_prefer_nv12 && nv12_target_size.is_some(),
    ));
    let want_nv12_bg = Arc::clone(&want_nv12);
    let stop = Arc::new(AtomicBool::new(false));
    let stop_bg = Arc::clone(&stop);
    let (wake_tx, wake_rx) = mpsc::sync_channel::<()>(2);
    let wake_cb = wake_tx.clone();
    let (ready_tx, ready_rx) = mpsc::sync_channel::<Result<()>>(1);

    let worker = std::thread::Builder::new()
        .name("flashpin-wgc-stream".into())
        .spawn(move || unsafe {
            let hr = CoInitializeEx(None, COINIT_MULTITHREADED);
            if hr.is_err() && hr != RPC_E_CHANGED_MODE {
                let _ = ready_tx.send(Err(CaptureError::Other(format!(
                    "WGC stream CoInitializeEx failed: {hr:?}"
                ))));
                return;
            }

            let init = init_wgc_stream(hmonitor_raw, hdr_white_nits);
            let Ok((mut d3d, frame_pool, session, is_hdr)) = init else {
                let err = init.err().unwrap();
                let _ = ready_tx.send(Err(err));
                return;
            };

            let token = match frame_pool.FrameArrived(&TypedEventHandler::<
                Direct3D11CaptureFramePool,
                windows::core::IInspectable,
            >::new(move |_, _| {
                let _ = wake_cb.try_send(());
                Ok(())
            })) {
                Ok(t) => t,
                Err(e) => {
                    let _ = session.Close();
                    let _ = frame_pool.Close();
                    let _ = ready_tx.send(Err(e.into()));
                    return;
                }
            };

            if let Err(e) = session.StartCapture() {
                let _ = frame_pool.RemoveFrameArrived(token);
                let _ = session.Close();
                let _ = frame_pool.Close();
                let _ = ready_tx.send(Err(e.into()));
                return;
            }
            let _ = ready_tx.send(Ok(()));

            let mut canvas_tex: Option<(u32, u32, ID3D11Texture2D)> = None;
            let mut crop_staging: Option<(u32, u32, ID3D11Texture2D)> = None;
            let mut gpu_nv12: Option<crate::GpuNv12Converter> = None;
            let mut gpu_nv12_failed = false;
            let mut frame_seq: u64 = 0;
            let mut last_processed: Option<Instant> = None;

            while !stop_bg.load(Ordering::Relaxed) {
                let _ = wake_rx.recv_timeout(Duration::from_millis(80));
                if stop_bg.load(Ordering::Relaxed) {
                    break;
                }

                // Cap GPU readback to ~40 Hz on high-refresh monitors (120/144/240 Hz) without
                // dropping a final screen change: wait remaining cooldown before draining newest.
                if let Some(prev) = last_processed {
                    let elapsed = prev.elapsed();
                    let min_interval = Duration::from_millis(25);
                    if elapsed < min_interval {
                        std::thread::sleep(min_interval - elapsed);
                        if stop_bg.load(Ordering::Relaxed) {
                            break;
                        }
                    }
                }

                // Drain to the freshest frame available in the pool.
                let mut newest = None;
                while let Ok(f) = frame_pool.TryGetNextFrame() {
                    if let Some(old) = newest.replace(f) {
                        let _ = old.Close();
                    }
                }
                let Some(frame) = newest else {
                    continue;
                };

                let target_nv12 = if !gpu_nv12_failed && want_nv12_bg.load(Ordering::Acquire) {
                    nv12_target_size
                } else {
                    None
                };

                if let Ok(payload) = process_stream_frame(
                    &mut d3d,
                    &frame,
                    local_crop,
                    is_hdr,
                    hdr_white_nits,
                    target_nv12,
                    &mut gpu_nv12,
                    &mut gpu_nv12_failed,
                    &mut canvas_tex,
                    &mut crop_staging,
                ) {
                    frame_seq = frame_seq.wrapping_add(1).max(1);
                    last_processed = Some(Instant::now());
                    if let Ok(mut guard) = latest_bg.lock() {
                        *guard = Some((frame_seq, payload));
                    }
                }
                let _ = frame.Close();
            }

            let _ = frame_pool.RemoveFrameArrived(token);
            let _ = session.Close();
            let _ = frame_pool.Close();
        })
        .map_err(|e| CaptureError::Other(format!("spawn WGC stream failed: {e}")))?;

    match ready_rx.recv_timeout(Duration::from_secs(3)) {
        Ok(Ok(())) => Ok(WgcStreamSession {
            latest,
            want_nv12,
            stop,
            wake_tx,
            worker: Some(worker),
        }),
        Ok(Err(e)) => {
            stop.store(true, Ordering::SeqCst);
            let _ = wake_tx.try_send(());
            let _ = worker.join();
            Err(e)
        }
        Err(_) => {
            stop.store(true, Ordering::SeqCst);
            let _ = wake_tx.try_send(());
            let _ = worker.join();
            Err(CaptureError::Timeout(3000))
        }
    }
}

unsafe fn init_wgc_stream(
    hmonitor_raw: isize,
    hdr_white_nits: Option<f32>,
) -> Result<(
    PersistentD3D,
    Direct3D11CaptureFramePool,
    GraphicsCaptureSession,
    bool,
)> {
    let d3d = PersistentD3D::create()?;
    let item: GraphicsCaptureItem = d3d
        .interop
        .CreateForMonitor(HMONITOR(hmonitor_raw as *mut _))?;
    let size = item.Size()?;
    if size.Width <= 0 || size.Height <= 0 {
        return Err(CaptureError::Other(
            "invalid monitor WGC stream size".into(),
        ));
    }
    let use_hdr = hdr_white_nits.is_some();
    let px_fmt = if use_hdr {
        DirectXPixelFormat::R16G16B16A16Float
    } else {
        DirectXPixelFormat::B8G8R8A8UIntNormalized
    };
    let frame_pool =
        Direct3D11CaptureFramePool::CreateFreeThreaded(&d3d.winrt_device, px_fmt, 2, size)?;
    let session: GraphicsCaptureSession = frame_pool.CreateCaptureSession(&item)?;
    let _ = session.SetIsCursorCaptureEnabled(false);
    let _ = session.SetIsBorderRequired(false);
    let _ = session.SetDirtyRegionMode(GraphicsCaptureDirtyRegionMode::ReportOnly);
    Ok((d3d, frame_pool, session, use_hdr))
}

#[allow(clippy::too_many_arguments)]
unsafe fn process_stream_frame(
    d3d: &mut PersistentD3D,
    frame: &windows::Graphics::Capture::Direct3D11CaptureFrame,
    local_crop: Rect,
    is_hdr: bool,
    hdr_white_nits: Option<f32>,
    nv12_target_size: Option<(u32, u32)>,
    gpu_nv12: &mut Option<crate::GpuNv12Converter>,
    gpu_nv12_failed: &mut bool,
    canvas_tex: &mut Option<(u32, u32, ID3D11Texture2D)>,
    crop_staging: &mut Option<(u32, u32, ID3D11Texture2D)>,
) -> Result<StreamFramePayload> {
    let surface = frame.Surface()?;
    let dxgi_access: IDirect3DDxgiInterfaceAccess = surface.cast()?;
    let raw_tex: ID3D11Texture2D = dxgi_access.GetInterface()?;
    let mut desc = D3D11_TEXTURE2D_DESC::default();
    raw_tex.GetDesc(&mut desc);

    // Convert HDR to BGRA8 on GPU if needed before canvas/crop.
    let src_bgra = if is_hdr && desc.Format == DXGI_FORMAT_R16G16B16A16_FLOAT {
        if let Some(ref mut hdr) = d3d.hdr_gpu {
            hdr.process_to_bgra8(
                &d3d.d3d_device,
                &d3d.d3d_context,
                &raw_tex,
                desc.Width,
                desc.Height,
                hdr_white_nits.unwrap_or(80.0),
                0,
            )?
        } else {
            return Err(CaptureError::Other(
                "GPU HDR shader unavailable in stream".into(),
            ));
        }
    } else {
        raw_tex
    };

    let need_full_init = canvas_tex
        .as_ref()
        .is_none_or(|(w, h, _)| *w != desc.Width || *h != desc.Height);
    if need_full_init {
        let cdesc = D3D11_TEXTURE2D_DESC {
            Width: desc.Width,
            Height: desc.Height,
            MipLevels: 1,
            ArraySize: 1,
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: D3D11_BIND_RENDER_TARGET.0 as u32,
            ..Default::default()
        };
        let mut new_canvas: Option<ID3D11Texture2D> = None;
        d3d.d3d_device
            .CreateTexture2D(&cdesc, None, Some(&mut new_canvas))?;
        let ctex =
            new_canvas.ok_or_else(|| CaptureError::Other("CreateTexture2D canvas null".into()))?;
        d3d.d3d_context.CopyResource(&ctex, &src_bgra);
        *canvas_tex = Some((desc.Width, desc.Height, ctex));
    } else {
        let ctex = &canvas_tex.as_ref().unwrap().2;
        let mut copied_dirty = false;
        if let Ok(dirty) = frame.DirtyRegions() {
            let count = dirty.Size().unwrap_or(0);
            if count > 0 {
                for i in 0..count {
                    if let Ok(r) = dirty.GetAt(i) {
                        let left = r.X.max(0) as u32;
                        let top = r.Y.max(0) as u32;
                        let right = (r.X + r.Width).min(desc.Width as i32).max(0) as u32;
                        let bottom = (r.Y + r.Height).min(desc.Height as i32).max(0) as u32;
                        if right > left && bottom > top {
                            let sbox = D3D11_BOX {
                                left,
                                top,
                                front: 0,
                                right,
                                bottom,
                                back: 1,
                            };
                            d3d.d3d_context.CopySubresourceRegion(
                                ctex,
                                0,
                                left,
                                top,
                                0,
                                &src_bgra,
                                0,
                                Some(&sbox),
                            );
                        }
                    }
                }
                copied_dirty = true;
            }
        }
        if !copied_dirty {
            d3d.d3d_context.CopyResource(ctex, &src_bgra);
        }
    }

    let cw = (local_crop.width as u32).min(desc.Width.saturating_sub(local_crop.x.max(0) as u32));
    let ch = (local_crop.height as u32).min(desc.Height.saturating_sub(local_crop.y.max(0) as u32));
    if cw == 0 || ch == 0 {
        return Err(CaptureError::InvalidRect(local_crop));
    }

    let ctex = &canvas_tex.as_ref().unwrap().2;
    let cx = local_crop.x.max(0) as u32;
    let cy = local_crop.y.max(0) as u32;

    if let Some((dst_w, dst_h)) = nv12_target_size {
        if !*gpu_nv12_failed {
            let need_new = gpu_nv12
                .as_ref()
                .is_none_or(|c| !c.matches(desc.Width, desc.Height, dst_w, dst_h));
            if need_new {
                match crate::GpuNv12Converter::new(
                    &d3d.d3d_device,
                    &d3d.d3d_context,
                    desc.Width,
                    desc.Height,
                    dst_w,
                    dst_h,
                ) {
                    Ok(conv) => *gpu_nv12 = Some(conv),
                    Err(_) => *gpu_nv12_failed = true,
                }
            }
            if let Some(ref mut conv) = gpu_nv12 {
                if let Ok(nv12_frame) =
                    conv.convert_and_readback(&d3d.d3d_context, ctex, cx, cy, cw, ch)
                {
                    return Ok(StreamFramePayload::Nv12(Arc::new(nv12_frame)));
                } else {
                    *gpu_nv12_failed = true;
                }
            }
        }
    }

    if crop_staging
        .as_ref()
        .is_none_or(|(w, h, _)| *w != cw || *h != ch)
    {
        let sdesc = D3D11_TEXTURE2D_DESC {
            Width: cw,
            Height: ch,
            MipLevels: 1,
            ArraySize: 1,
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Usage: D3D11_USAGE_STAGING,
            BindFlags: 0,
            CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
            ..Default::default()
        };
        let mut st: Option<ID3D11Texture2D> = None;
        d3d.d3d_device
            .CreateTexture2D(&sdesc, None, Some(&mut st))?;
        let stex = st.ok_or_else(|| CaptureError::Other("CreateTexture2D crop null".into()))?;
        *crop_staging = Some((cw, ch, stex));
    }

    let stex = &crop_staging.as_ref().unwrap().2;
    let sbox = D3D11_BOX {
        left: cx,
        top: cy,
        front: 0,
        right: cx + cw,
        bottom: cy + ch,
        back: 1,
    };
    d3d.d3d_context
        .CopySubresourceRegion(stex, 0, 0, 0, 0, ctex, 0, Some(&sbox));

    let mapped = d3d.map_with_do_not_wait(stex)?;
    let row_bytes = (cw as usize) * 4;
    let pitch = mapped.RowPitch as usize;
    let src_ptr = mapped.pData as *const u8;
    let mut bgra = vec![0u8; row_bytes * (ch as usize)];
    for row in 0..(ch as usize) {
        let src_slice = std::slice::from_raw_parts(src_ptr.add(row * pitch), row_bytes);
        bgra[row * row_bytes..(row + 1) * row_bytes].copy_from_slice(src_slice);
    }
    d3d.d3d_context.Unmap(stex, 0);

    Ok(StreamFramePayload::Bgra(Arc::new(CapturedImage::new(
        cw, ch, bgra,
    )?)))
}
