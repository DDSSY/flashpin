use std::ffi::c_void;
use std::mem::size_of;

use windows::core::{s, PCSTR};
use windows::Win32::Graphics::Direct3D::Fxc::D3DCompile;
use windows::Win32::Graphics::Direct3D::{
    ID3DBlob, D3D11_SRV_DIMENSION_TEXTURE2D, D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST,
};
use windows::Win32::Graphics::Direct3D11::{
    ID3D11Buffer, ID3D11Device, ID3D11DeviceContext, ID3D11PixelShader, ID3D11RenderTargetView,
    ID3D11SamplerState, ID3D11ShaderResourceView, ID3D11Texture2D, ID3D11VertexShader,
    D3D11_BIND_CONSTANT_BUFFER, D3D11_BIND_RENDER_TARGET, D3D11_BIND_SHADER_RESOURCE,
    D3D11_BUFFER_DESC, D3D11_COMPARISON_NEVER, D3D11_CPU_ACCESS_WRITE,
    D3D11_FILTER_MIN_MAG_MIP_POINT, D3D11_MAPPED_SUBRESOURCE, D3D11_MAP_WRITE_DISCARD,
    D3D11_RENDER_TARGET_VIEW_DESC, D3D11_RESOURCE_DIMENSION_TEXTURE2D,
    D3D11_RTV_DIMENSION_TEXTURE2D, D3D11_SAMPLER_DESC, D3D11_SHADER_RESOURCE_VIEW_DESC,
    D3D11_TEXTURE2D_DESC, D3D11_TEXTURE_ADDRESS_CLAMP, D3D11_USAGE_DEFAULT, D3D11_USAGE_DYNAMIC,
    D3D11_VIEWPORT,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_R16G16B16A16_FLOAT, DXGI_SAMPLE_DESC,
};

use crate::{CaptureError, Result};

const HDR_TO_SDR_HLSL: &str = r#"
cbuffer HdrParams : register(b0)
{
    float sdrWhiteScale;
    float rotationTurns;
    float2 _pad;
};

struct VSOut
{
    float4 pos : SV_Position;
    float2 uv  : TEXCOORD0;
};

VSOut VSMain(uint vid : SV_VertexID)
{
    VSOut o;
    float2 p = float2((vid == 1) ? 3.0 : -1.0, (vid == 2) ? -3.0 : 1.0);
    o.pos = float4(p, 0.0, 1.0);
    float2 uv = float2((p.x + 1.0) * 0.5, (1.0 - p.y) * 0.5);
    if (rotationTurns > 0.5 && rotationTurns < 1.5) {
        uv = float2(1.0 - uv.y, uv.x);
    } else if (rotationTurns >= 1.5 && rotationTurns < 2.5) {
        uv = float2(1.0 - uv.x, 1.0 - uv.y);
    } else if (rotationTurns >= 2.5) {
        uv = float2(uv.y, 1.0 - uv.x);
    }
    o.uv = uv;
    return o;
}

Texture2D<float4> srcTex : register(t0);
SamplerState samp0 : register(s0);

float3 LinearToSRGB(float3 c)
{
    c = saturate(c);
    float3 low = c * 12.92;
    float3 high = 1.055 * pow(max(c, 1e-6), 1.0 / 2.4) - 0.055;
    return (c <= 0.0031308) ? low : high;
}

float3 AdjustHDRtoSDR(float3 rgb)
{
    float3 lin = max(rgb, 0.0) * sdrWhiteScale;
    float3 mapped = lin / (1.0 + lin * 0.15);
    return LinearToSRGB(mapped);
}

float4 PSMain(VSOut i) : SV_Target
{
    float4 hdr = srcTex.Sample(samp0, i.uv);
    float3 sdr = AdjustHDRtoSDR(hdr.rgb);
    return float4(sdr, 1.0);
}
"#;

#[repr(C)]
#[derive(Clone, Copy)]
struct HdrCbufferData {
    sdr_white_scale: f32,
    rotation_turns: f32,
    _pad: [f32; 2],
}

/// GPU-side D3D11 HLSL pipeline (`AdjustHDRtoSDR` + rotation) converting `R16G16B16A16_FLOAT` -> `B8G8R8A8_UNORM`.
pub struct HdrGpuProcessor {
    vs: ID3D11VertexShader,
    ps: ID3D11PixelShader,
    sampler: ID3D11SamplerState,
    cbuffer: ID3D11Buffer,
    rt_cache: Option<(u32, u32, ID3D11Texture2D, ID3D11RenderTargetView)>,
}

unsafe fn compile_hlsl(entry: PCSTR, target: PCSTR) -> Result<ID3DBlob> {
    let mut blob: Option<ID3DBlob> = None;
    let mut err_blob: Option<ID3DBlob> = None;
    let res = D3DCompile(
        HDR_TO_SDR_HLSL.as_ptr() as *const c_void,
        HDR_TO_SDR_HLSL.len(),
        s!("hdr_to_sdr.hlsl"),
        None,
        None,
        entry,
        target,
        0,
        0,
        &mut blob,
        Some(&mut err_blob),
    );
    if let Err(e) = res {
        let detail = err_blob
            .map(|b| {
                let ptr = b.GetBufferPointer() as *const u8;
                let len = b.GetBufferSize();
                if ptr.is_null() || len == 0 {
                    String::new()
                } else {
                    String::from_utf8_lossy(std::slice::from_raw_parts(ptr, len)).to_string()
                }
            })
            .unwrap_or_default();
        return Err(CaptureError::Other(format!(
            "HLSL D3DCompile failed: {e}; {detail}"
        )));
    }
    blob.ok_or_else(|| CaptureError::Other("D3DCompile returned null blob".into()))
}

impl HdrGpuProcessor {
    /// Compiles the embedded HDR->SDR HLSL shaders and creates reusable D3D11 pipeline state.
    ///
    /// # Safety
    /// Caller must supply a valid D3D11 device synchronized on the active thread/context.
    pub unsafe fn new(device: &ID3D11Device) -> Result<Self> {
        let vs_blob = compile_hlsl(s!("VSMain"), s!("vs_5_0"))?;
        let ps_blob = compile_hlsl(s!("PSMain"), s!("ps_5_0"))?;

        let vs_bytes = std::slice::from_raw_parts(
            vs_blob.GetBufferPointer() as *const u8,
            vs_blob.GetBufferSize(),
        );
        let ps_bytes = std::slice::from_raw_parts(
            ps_blob.GetBufferPointer() as *const u8,
            ps_blob.GetBufferSize(),
        );

        let mut vs: Option<ID3D11VertexShader> = None;
        device.CreateVertexShader(vs_bytes, None, Some(&mut vs))?;
        let vs =
            vs.ok_or_else(|| CaptureError::Other("CreateVertexShader returned null".into()))?;

        let mut ps: Option<ID3D11PixelShader> = None;
        device.CreatePixelShader(ps_bytes, None, Some(&mut ps))?;
        let ps = ps.ok_or_else(|| CaptureError::Other("CreatePixelShader returned null".into()))?;

        let samp_desc = D3D11_SAMPLER_DESC {
            Filter: D3D11_FILTER_MIN_MAG_MIP_POINT,
            AddressU: D3D11_TEXTURE_ADDRESS_CLAMP,
            AddressV: D3D11_TEXTURE_ADDRESS_CLAMP,
            AddressW: D3D11_TEXTURE_ADDRESS_CLAMP,
            ComparisonFunc: D3D11_COMPARISON_NEVER,
            MaxLOD: f32::MAX,
            ..Default::default()
        };
        let mut sampler: Option<ID3D11SamplerState> = None;
        device.CreateSamplerState(&samp_desc, Some(&mut sampler))?;
        let sampler = sampler
            .ok_or_else(|| CaptureError::Other("CreateSamplerState returned null".into()))?;

        let cb_desc = D3D11_BUFFER_DESC {
            ByteWidth: size_of::<HdrCbufferData>() as u32,
            Usage: D3D11_USAGE_DYNAMIC,
            BindFlags: D3D11_BIND_CONSTANT_BUFFER.0 as u32,
            CPUAccessFlags: D3D11_CPU_ACCESS_WRITE.0 as u32,
            ..Default::default()
        };
        let mut cbuffer: Option<ID3D11Buffer> = None;
        device.CreateBuffer(&cb_desc, None, Some(&mut cbuffer))?;
        let cbuffer =
            cbuffer.ok_or_else(|| CaptureError::Other("CreateBuffer returned null".into()))?;

        Ok(Self {
            vs,
            ps,
            sampler,
            cbuffer,
            rt_cache: None,
        })
    }

    unsafe fn ensure_rt(
        &mut self,
        device: &ID3D11Device,
        width: u32,
        height: u32,
    ) -> Result<(ID3D11Texture2D, ID3D11RenderTargetView)> {
        if let Some((cw, ch, ref tex, ref rtv)) = self.rt_cache {
            if cw == width && ch == height {
                return Ok((tex.clone(), rtv.clone()));
            }
        }
        let tex_desc = D3D11_TEXTURE2D_DESC {
            Width: width,
            Height: height,
            MipLevels: 1,
            ArraySize: 1,
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: (D3D11_BIND_RENDER_TARGET | D3D11_BIND_SHADER_RESOURCE).0 as u32,
            ..Default::default()
        };
        let mut tex: Option<ID3D11Texture2D> = None;
        device.CreateTexture2D(&tex_desc, None, Some(&mut tex))?;
        let tex = tex.ok_or_else(|| CaptureError::Other("CreateTexture2D RT null".into()))?;

        let rtv_desc = D3D11_RENDER_TARGET_VIEW_DESC {
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            ViewDimension: D3D11_RTV_DIMENSION_TEXTURE2D,
            ..Default::default()
        };
        let mut rtv: Option<ID3D11RenderTargetView> = None;
        device.CreateRenderTargetView(&tex, Some(&rtv_desc), Some(&mut rtv))?;
        let rtv = rtv.ok_or_else(|| CaptureError::Other("CreateRenderTargetView null".into()))?;

        self.rt_cache = Some((width, height, tex.clone(), rtv.clone()));
        Ok((tex, rtv))
    }

    /// Runs `AdjustHDRtoSDR` shader on `src_tex` (`R16G16B16A16_FLOAT`) and returns a reusable `B8G8R8A8_UNORM` texture.
    ///
    /// # Safety
    /// Caller must pass valid `device`, immediate `ctx`, and a matching `R16G16B16A16_FLOAT` `src_tex`.
    #[allow(clippy::too_many_arguments)]
    pub unsafe fn process_to_bgra8(
        &mut self,
        device: &ID3D11Device,
        ctx: &ID3D11DeviceContext,
        src_tex: &ID3D11Texture2D,
        width: u32,
        height: u32,
        sdr_white_nits: f32,
        rotation_deg: u16,
    ) -> Result<ID3D11Texture2D> {
        let srv_desc = D3D11_SHADER_RESOURCE_VIEW_DESC {
            Format: DXGI_FORMAT_R16G16B16A16_FLOAT,
            ViewDimension: D3D11_SRV_DIMENSION_TEXTURE2D,
            Anonymous: windows::Win32::Graphics::Direct3D11::D3D11_SHADER_RESOURCE_VIEW_DESC_0 {
                Texture2D: windows::Win32::Graphics::Direct3D11::D3D11_TEX2D_SRV {
                    MostDetailedMip: 0,
                    MipLevels: 1,
                },
            },
        };
        let mut srv: Option<ID3D11ShaderResourceView> = None;
        device.CreateShaderResourceView(src_tex, Some(&srv_desc), Some(&mut srv))?;
        let srv = srv.ok_or_else(|| CaptureError::Other("CreateShaderResourceView null".into()))?;

        let (rt_tex, rtv) = self.ensure_rt(device, width, height)?;

        let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
        ctx.Map(
            &self.cbuffer,
            0,
            D3D11_MAP_WRITE_DISCARD,
            0,
            Some(&mut mapped),
        )?;
        let turns = match rotation_deg % 360 {
            90 => 1.0,
            180 => 2.0,
            270 => 3.0,
            _ => 0.0,
        };
        let data = HdrCbufferData {
            sdr_white_scale: 80.0 / sdr_white_nits.max(80.0),
            rotation_turns: turns,
            _pad: [0.0, 0.0],
        };
        std::ptr::copy_nonoverlapping(&data, mapped.pData as *mut HdrCbufferData, 1);
        ctx.Unmap(&self.cbuffer, 0);

        let vp = D3D11_VIEWPORT {
            TopLeftX: 0.0,
            TopLeftY: 0.0,
            Width: width as f32,
            Height: height as f32,
            MinDepth: 0.0,
            MaxDepth: 1.0,
        };

        ctx.IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
        ctx.IASetInputLayout(None);
        ctx.VSSetShader(&self.vs, None);
        ctx.VSSetConstantBuffers(0, Some(&[Some(self.cbuffer.clone())]));
        ctx.PSSetShader(&self.ps, None);
        ctx.PSSetConstantBuffers(0, Some(&[Some(self.cbuffer.clone())]));
        ctx.PSSetShaderResources(0, Some(&[Some(srv.clone())]));
        ctx.PSSetSamplers(0, Some(&[Some(self.sampler.clone())]));
        ctx.RSSetViewports(Some(&[vp]));
        ctx.OMSetRenderTargets(Some(&[Some(rtv.clone())]), None);
        ctx.Draw(3, 0);

        // Unbind SRV/RTV cleanly before next frame.
        ctx.OMSetRenderTargets(None, None);
        ctx.PSSetShaderResources(0, Some(&[None]));
        let _ = D3D11_RESOURCE_DIMENSION_TEXTURE2D;

        Ok(rt_tex)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hlsl_hdr_shader_compiles_with_d3dcompile() {
        unsafe {
            let vs = compile_hlsl(s!("VSMain"), s!("vs_5_0")).expect("VS compile");
            let ps = compile_hlsl(s!("PSMain"), s!("ps_5_0")).expect("PS compile");
            assert!(vs.GetBufferSize() > 32);
            assert!(ps.GetBufferSize() > 32);
        }
    }
}
