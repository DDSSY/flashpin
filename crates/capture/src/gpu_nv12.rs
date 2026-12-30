use std::mem::size_of;

use windows::core::Interface;
use windows::Win32::Foundation::RECT;
use windows::Win32::Graphics::Direct3D11::{
    ID3D11Device, ID3D11DeviceContext, ID3D11Texture2D, ID3D11VideoContext, ID3D11VideoDevice,
    ID3D11VideoProcessor, ID3D11VideoProcessorEnumerator, ID3D11VideoProcessorInputView,
    ID3D11VideoProcessorOutputView, D3D11_BIND_RENDER_TARGET, D3D11_CPU_ACCESS_READ,
    D3D11_TEXTURE2D_DESC, D3D11_USAGE_DEFAULT, D3D11_USAGE_STAGING,
    D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE, D3D11_VIDEO_PROCESSOR_COLOR_SPACE,
    D3D11_VIDEO_PROCESSOR_CONTENT_DESC, D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC,
    D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC, D3D11_VIDEO_PROCESSOR_STREAM,
    D3D11_VIDEO_USAGE_OPTIMAL_SPEED, D3D11_VPIV_DIMENSION_TEXTURE2D,
    D3D11_VPOV_DIMENSION_TEXTURE2D,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_NV12, DXGI_RATIONAL, DXGI_SAMPLE_DESC,
};

use crate::{CaptureError, Result};

/// Compact tightly-packed NV12 frame (`Y` plane followed by interleaved `UV` plane).
#[derive(Debug, Clone)]
pub struct Nv12Frame {
    pub width: u32,
    pub height: u32,
    pub data: Vec<u8>,
}

/// GPU-accelerated `BGRA8 -> NV12` color converter & scaler backed by `ID3D11VideoProcessor`.
///
/// Converts and scales on the GPU so only 1.5 bytes/px (`NV12`) cross PCIe during staging
/// readback instead of 4 bytes/px (`BGRA8`), eliminating CPU color conversion and scaling.
pub struct GpuNv12Converter {
    video_device: ID3D11VideoDevice,
    video_context: ID3D11VideoContext,
    enumerator: ID3D11VideoProcessorEnumerator,
    processor: ID3D11VideoProcessor,
    input_view_cache: Option<(usize, ID3D11VideoProcessorInputView)>,
    nv12_target: ID3D11Texture2D,
    nv12_staging: ID3D11Texture2D,
    output_view: ID3D11VideoProcessorOutputView,
    src_w: u32,
    src_h: u32,
    dst_w: u32,
    dst_h: u32,
}

impl GpuNv12Converter {
    /// Initializes a D3D11 Video Processor targeting `(dst_w, dst_h)` (rounded down to even).
    /// Fails cleanly when the adapter lacks D3D11 video processing support so callers can fall
    /// back to the CPU fixed-point NV12 path.
    pub fn new(
        device: &ID3D11Device,
        context: &ID3D11DeviceContext,
        src_w: u32,
        src_h: u32,
        dst_w: u32,
        dst_h: u32,
    ) -> Result<Self> {
        let dst_w = (dst_w & !1).max(16);
        let dst_h = (dst_h & !1).max(16);
        let src_w = src_w.max(16);
        let src_h = src_h.max(16);

        unsafe {
            let video_device: ID3D11VideoDevice = device.cast()?;
            let video_context: ID3D11VideoContext = context.cast()?;

            let content_desc = D3D11_VIDEO_PROCESSOR_CONTENT_DESC {
                InputFrameFormat: D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE,
                InputFrameRate: DXGI_RATIONAL {
                    Numerator: 30,
                    Denominator: 1,
                },
                InputWidth: src_w,
                InputHeight: src_h,
                OutputFrameRate: DXGI_RATIONAL {
                    Numerator: 30,
                    Denominator: 1,
                },
                OutputWidth: dst_w,
                OutputHeight: dst_h,
                Usage: D3D11_VIDEO_USAGE_OPTIMAL_SPEED,
            };

            let enumerator = video_device.CreateVideoProcessorEnumerator(&content_desc)?;
            let processor = video_device.CreateVideoProcessor(&enumerator, 0)?;

            let target_desc = D3D11_TEXTURE2D_DESC {
                Width: dst_w,
                Height: dst_h,
                MipLevels: 1,
                ArraySize: 1,
                Format: DXGI_FORMAT_NV12,
                SampleDesc: DXGI_SAMPLE_DESC {
                    Count: 1,
                    Quality: 0,
                },
                Usage: D3D11_USAGE_DEFAULT,
                BindFlags: D3D11_BIND_RENDER_TARGET.0 as u32,
                ..Default::default()
            };
            let mut nv12_target: Option<ID3D11Texture2D> = None;
            device.CreateTexture2D(&target_desc, None, Some(&mut nv12_target))?;
            let nv12_target = nv12_target
                .ok_or_else(|| CaptureError::Other("CreateTexture2D NV12 target null".into()))?;

            let staging_desc = D3D11_TEXTURE2D_DESC {
                Width: dst_w,
                Height: dst_h,
                MipLevels: 1,
                ArraySize: 1,
                Format: DXGI_FORMAT_NV12,
                SampleDesc: DXGI_SAMPLE_DESC {
                    Count: 1,
                    Quality: 0,
                },
                Usage: D3D11_USAGE_STAGING,
                BindFlags: 0,
                CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
                ..Default::default()
            };
            let mut nv12_staging: Option<ID3D11Texture2D> = None;
            device.CreateTexture2D(&staging_desc, None, Some(&mut nv12_staging))?;
            let nv12_staging = nv12_staging
                .ok_or_else(|| CaptureError::Other("CreateTexture2D NV12 staging null".into()))?;

            let out_view_desc = D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC {
                ViewDimension: D3D11_VPOV_DIMENSION_TEXTURE2D,
                ..Default::default()
            };
            let mut output_view: Option<ID3D11VideoProcessorOutputView> = None;
            video_device.CreateVideoProcessorOutputView(
                &nv12_target,
                &enumerator,
                &out_view_desc,
                Some(&mut output_view),
            )?;
            let output_view = output_view
                .ok_or_else(|| CaptureError::Other("CreateVideoProcessorOutputView null".into()))?;

            // Disable automatic driver post-processing so screen text stays crisp.
            video_context.VideoProcessorSetStreamAutoProcessingMode(&processor, 0, false);

            // Explicitly declare Full-range sRGB (0-255) input -> Studio-range BT.601 (16-235) NV12 output
            // so drivers never guess wrong range/matrix and wash out whites/grays.
            let in_cs = D3D11_VIDEO_PROCESSOR_COLOR_SPACE {
                // Usage=0, RGB_Range=0 (0-255), YCbCr_Matrix=0 (BT.601), Nominal_Range=2 (0-255)
                _bitfield: 2 << 4,
            };
            let out_cs = D3D11_VIDEO_PROCESSOR_COLOR_SPACE {
                // Usage=0, RGB_Range=0, YCbCr_Matrix=0 (BT.601), Nominal_Range=1 (16-235)
                _bitfield: 1 << 4,
            };
            video_context.VideoProcessorSetStreamColorSpace(&processor, 0, &in_cs);
            video_context.VideoProcessorSetOutputColorSpace(&processor, &out_cs);

            Ok(Self {
                video_device,
                video_context,
                enumerator,
                processor,
                input_view_cache: None,
                nv12_target,
                nv12_staging,
                output_view,
                src_w,
                src_h,
                dst_w,
                dst_h,
            })
        }
    }

    pub fn matches(&self, src_w: u32, src_h: u32, dst_w: u32, dst_h: u32) -> bool {
        self.src_w == src_w.max(16)
            && self.src_h == src_h.max(16)
            && self.dst_w == (dst_w & !1).max(16)
            && self.dst_h == (dst_h & !1).max(16)
    }

    /// Converts the cropped rectangle `(crop_x, crop_y, crop_w, crop_h)` inside `bgra_tex`
    /// directly to tightly-packed `NV12` on the GPU and reads back only the NV12 planes.
    ///
    /// # Safety
    /// `bgra_tex` must belong to the same `ID3D11Device` that created this converter and be
    /// formatted as `DXGI_FORMAT_B8G8R8A8_UNORM`.
    pub unsafe fn convert_and_readback(
        &mut self,
        context: &ID3D11DeviceContext,
        bgra_tex: &ID3D11Texture2D,
        crop_x: u32,
        crop_y: u32,
        crop_w: u32,
        crop_h: u32,
    ) -> Result<Nv12Frame> {
        let mut tdesc = D3D11_TEXTURE2D_DESC::default();
        bgra_tex.GetDesc(&mut tdesc);
        if tdesc.Format != DXGI_FORMAT_B8G8R8A8_UNORM {
            return Err(CaptureError::Other(
                "GpuNv12Converter expects DXGI_FORMAT_B8G8R8A8_UNORM input".into(),
            ));
        }

        let tex_key = bgra_tex.as_raw() as usize;
        let in_view = match self.input_view_cache {
            Some((k, ref v)) if k == tex_key => v.clone(),
            _ => {
                let in_desc = D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC {
                    FourCC: 0,
                    ViewDimension: D3D11_VPIV_DIMENSION_TEXTURE2D,
                    ..Default::default()
                };
                let mut v: Option<ID3D11VideoProcessorInputView> = None;
                self.video_device.CreateVideoProcessorInputView(
                    bgra_tex,
                    &self.enumerator,
                    &in_desc,
                    Some(&mut v),
                )?;
                let view = v.ok_or_else(|| {
                    CaptureError::Other("CreateVideoProcessorInputView null".into())
                })?;
                self.input_view_cache = Some((tex_key, view.clone()));
                view
            }
        };

        let src_rect = RECT {
            left: crop_x as i32,
            top: crop_y as i32,
            right: (crop_x + crop_w).min(tdesc.Width) as i32,
            bottom: (crop_y + crop_h).min(tdesc.Height) as i32,
        };
        let dst_rect = RECT {
            left: 0,
            top: 0,
            right: self.dst_w as i32,
            bottom: self.dst_h as i32,
        };
        self.video_context.VideoProcessorSetStreamSourceRect(
            &self.processor,
            0,
            true,
            Some(&src_rect),
        );
        self.video_context.VideoProcessorSetStreamDestRect(
            &self.processor,
            0,
            true,
            Some(&dst_rect),
        );
        self.video_context.VideoProcessorSetOutputTargetRect(
            &self.processor,
            true,
            Some(&dst_rect),
        );

        let mut stream = D3D11_VIDEO_PROCESSOR_STREAM {
            Enable: true.into(),
            OutputIndex: 0,
            InputFrameOrField: 0,
            PastFrames: 0,
            FutureFrames: 0,
            ppPastSurfaces: std::ptr::null_mut(),
            pInputSurface: std::mem::ManuallyDrop::new(Some(in_view)),
            ppFutureSurfaces: std::ptr::null_mut(),
            ppPastSurfacesRight: std::ptr::null_mut(),
            pInputSurfaceRight: std::mem::ManuallyDrop::new(None),
            ppFutureSurfacesRight: std::ptr::null_mut(),
        };

        let blt_res = self.video_context.VideoProcessorBlt(
            &self.processor,
            &self.output_view,
            0,
            std::slice::from_ref(&stream),
        );
        std::mem::ManuallyDrop::drop(&mut stream.pInputSurface);
        blt_res?;

        context.CopyResource(&self.nv12_staging, &self.nv12_target);

        let mut mapped = Default::default();
        context.Map(
            &self.nv12_staging,
            0,
            windows::Win32::Graphics::Direct3D11::D3D11_MAP_READ,
            0,
            Some(&mut mapped),
        )?;

        let w = self.dst_w as usize;
        let h = self.dst_h as usize;
        let y_bytes = w * h;
        let uv_rows = h / 2;
        let uv_bytes = w * uv_rows;
        let pitch = mapped.RowPitch as usize;
        let src_ptr = mapped.pData as *const u8;

        let mut out = vec![0u8; y_bytes + uv_bytes];
        for row in 0..h {
            let src_slice = std::slice::from_raw_parts(src_ptr.add(row * pitch), w);
            out[row * w..(row + 1) * w].copy_from_slice(src_slice);
        }
        let uv_src_base = src_ptr.add(h * pitch);
        for row in 0..uv_rows {
            let src_slice = std::slice::from_raw_parts(uv_src_base.add(row * pitch), w);
            let dst_off = y_bytes + row * w;
            out[dst_off..dst_off + w].copy_from_slice(src_slice);
        }
        context.Unmap(&self.nv12_staging, 0);

        let _ = size_of::<D3D11_VIDEO_PROCESSOR_STREAM>();
        Ok(Nv12Frame {
            width: self.dst_w,
            height: self.dst_h,
            data: out,
        })
    }
}
