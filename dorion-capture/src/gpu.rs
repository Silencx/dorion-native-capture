//! Scales and converts captured frames on the GPU (the video processor, the same hardware
//! block used for video playback) and reads back only the small NV12 result.
//!
//! Every GPU resource is created once and reused, and read-back uses a ring of staging
//! textures that are read two frames later, so the CPU never waits on the GPU and the game's
//! GPU work is never stalled.
//!
//! Frames of an HDR screen (16-bit float) first go through a small shader that brings them back to
//! normal brightness.

use windows::core::{s, Interface, PCSTR};
use windows::Win32::Graphics::Direct3D::Fxc::{D3DCompile, D3DCOMPILE_OPTIMIZATION_LEVEL3};
use windows::Win32::Graphics::Direct3D::{ID3DBlob, D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST};
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::Win32::Graphics::Dxgi::DXGI_ERROR_WAS_STILL_DRAWING;

type Result<T> = windows::core::Result<T>;

const RING: usize = 3;
/// Linear light, 1.0 = 80 nits: how Windows delivers HDR screens.
const HDR_FORMAT: DXGI_FORMAT = DXGI_FORMAT_R16G16B16A16_FLOAT;

pub struct Converter {
    src_size: (u32, u32),
    dst_size: (u32, u32),
    context: ID3D11DeviceContext,
    video_context: ID3D11VideoContext1,
    processor: ID3D11VideoProcessor,
    input_tex: ID3D11Texture2D,
    /// Only for HDR frames: draws them into `input_tex`.
    hdr: Option<Hdr>,
    input_view: ID3D11VideoProcessorInputView,
    output_tex: ID3D11Texture2D,
    output_view: ID3D11VideoProcessorOutputView,
    staging: Vec<ID3D11Texture2D>,
    /// Timestamp (µs) of the frame each staging texture holds.
    staged_ts: [Option<u64>; RING],
    next: usize,
}

impl Converter {
    /// `white`: the level of normal white in the frames (only used for HDR frames).
    pub fn new(
        device: &ID3D11Device,
        context: &ID3D11DeviceContext,
        src_format: DXGI_FORMAT,
        src_size: (u32, u32),
        dst_size: (u32, u32),
        white: f32,
    ) -> Result<Self> {
        unsafe {
            let video_device: ID3D11VideoDevice = device.cast()?;
            let video_context: ID3D11VideoContext1 = context.cast()?;

            let content = D3D11_VIDEO_PROCESSOR_CONTENT_DESC {
                InputFrameFormat: D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE,
                InputFrameRate: DXGI_RATIONAL { Numerator: 30, Denominator: 1 },
                InputWidth: src_size.0,
                InputHeight: src_size.1,
                OutputFrameRate: DXGI_RATIONAL { Numerator: 30, Denominator: 1 },
                OutputWidth: dst_size.0,
                OutputHeight: dst_size.1,
                Usage: D3D11_VIDEO_USAGE_OPTIMAL_SPEED,
            };
            let enumerator = video_device.CreateVideoProcessorEnumerator(&content)?;
            let processor = video_device.CreateVideoProcessor(&enumerator, 0)?;

            // Our own copy of the captured frame, so the capture's buffer is released at once.
            let input_tex = texture(
                device,
                src_size,
                if src_format == HDR_FORMAT { DXGI_FORMAT_B8G8R8A8_UNORM } else { src_format },
                D3D11_USAGE_DEFAULT,
                (D3D11_BIND_RENDER_TARGET.0 | D3D11_BIND_SHADER_RESOURCE.0) as u32,
                0,
            )?;
            let hdr = if src_format == HDR_FORMAT { Some(Hdr::new(device, src_size, &input_tex, white)?) } else { None };
            let in_desc = D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC {
                FourCC: 0,
                ViewDimension: D3D11_VPIV_DIMENSION_TEXTURE2D,
                Anonymous: D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC_0 {
                    Texture2D: D3D11_TEX2D_VPIV { MipSlice: 0, ArraySlice: 0 },
                },
            };
            let mut input_view = None;
            video_device.CreateVideoProcessorInputView(&input_tex, &enumerator, &in_desc, Some(&mut input_view))?;

            let output_tex = texture(
                device,
                dst_size,
                DXGI_FORMAT_NV12,
                D3D11_USAGE_DEFAULT,
                D3D11_BIND_RENDER_TARGET.0 as u32,
                0,
            )?;
            let out_desc = D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC {
                ViewDimension: D3D11_VPOV_DIMENSION_TEXTURE2D,
                Anonymous: D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC_0 {
                    Texture2D: D3D11_TEX2D_VPOV { MipSlice: 0 },
                },
            };
            let mut output_view = None;
            video_device.CreateVideoProcessorOutputView(&output_tex, &enumerator, &out_desc, Some(&mut output_view))?;

            let staging = (0..RING)
                .map(|_| texture(device, dst_size, DXGI_FORMAT_NV12, D3D11_USAGE_STAGING, 0, D3D11_CPU_ACCESS_READ.0 as u32))
                .collect::<Result<Vec<_>>>()?;

            // Screen pixels are full-range sRGB; output is standard video (BT.709, 16-235).
            video_context.VideoProcessorSetStreamColorSpace1(&processor, 0, DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709);
            video_context.VideoProcessorSetOutputColorSpace1(&processor, DXGI_COLOR_SPACE_YCBCR_STUDIO_G22_LEFT_P709);
            video_context.VideoProcessorSetStreamAutoProcessingMode(&processor, 0, false);

            Ok(Self {
                src_size,
                dst_size,
                context: context.clone(),
                video_context,
                processor,
                input_tex,
                hdr,
                input_view: input_view.ok_or_else(|| windows::core::Error::from_hresult(windows::core::HRESULT(-1)))?,
                output_tex,
                output_view: output_view.ok_or_else(|| windows::core::Error::from_hresult(windows::core::HRESULT(-1)))?,
                staging,
                staged_ts: [None; RING],
                next: 0,
            })
        }
    }

    pub fn matches(&self, src_size: (u32, u32), dst_size: (u32, u32)) -> bool {
        self.src_size == src_size && self.dst_size == dst_size
    }

    /// Queues `frame` for conversion and returns an older, finished frame if one is ready,
    /// as (timestamp, NV12 bytes appended to `out`).
    pub fn push(&mut self, frame: &ID3D11Texture2D, ts: u64, out: &mut Vec<u8>) -> Result<Option<u64>> {
        let slot = self.next;
        self.next = (self.next + 1) % RING;
        self.convert_into(frame, slot)?;
        self.staged_ts[slot] = Some(ts);

        // Read the oldest one (queued RING-1 frames ago) if the GPU is done with it.
        let old = self.next;
        let Some(old_ts) = self.staged_ts[old] else { return Ok(None) };
        if !self.read(old, false, out)? {
            return Ok(None);
        }
        self.staged_ts[old] = None;
        Ok(Some(old_ts))
    }

    /// Converts one frame and waits for it: for a one-off small picture (window preview), not
    /// for streaming. Appends the NV12 bytes to `out`.
    pub fn snapshot(&mut self, frame: &ID3D11Texture2D, out: &mut Vec<u8>) -> Result<()> {
        self.convert_into(frame, 0)?;
        self.read(0, true, out)?;
        Ok(())
    }

    fn convert_into(&mut self, frame: &ID3D11Texture2D, slot: usize) -> Result<()> {
        unsafe {
            match &self.hdr {
                Some(hdr) => hdr.draw(&self.context, frame, self.src_size),
                None => self.context.CopyResource(&self.input_tex, frame),
            }
            let stream = D3D11_VIDEO_PROCESSOR_STREAM {
                Enable: true.into(),
                pInputSurface: std::mem::ManuallyDrop::new(Some(self.input_view.clone())),
                ..Default::default()
            };
            let streams = [stream];
            let blt = self.video_context.VideoProcessorBlt(&self.processor, &self.output_view, 0, &streams);
            let [mut stream] = streams;
            std::mem::ManuallyDrop::drop(&mut stream.pInputSurface);
            blt?;
            self.context.CopyResource(&self.staging[slot], &self.output_tex);
            Ok(())
        }
    }

    /// Copies staging texture `slot` into `out`. Without `wait`, returns false if the GPU is
    /// not done with it yet (never stalls).
    fn read(&mut self, slot: usize, wait: bool, out: &mut Vec<u8>) -> Result<bool> {
        unsafe {
            let flags = if wait { 0 } else { D3D11_MAP_FLAG_DO_NOT_WAIT.0 as u32 };
            let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
            match self.context.Map(&self.staging[slot], 0, D3D11_MAP_READ, flags, Some(&mut mapped)) {
                Ok(()) => {}
                Err(e) if !wait && e.code() == DXGI_ERROR_WAS_STILL_DRAWING => return Ok(false),
                Err(e) => return Err(e),
            }
            let (w, h) = (self.dst_size.0 as usize, self.dst_size.1 as usize);
            let pitch = mapped.RowPitch as usize;
            let base = mapped.pData as *const u8;
            // NV12: h rows of Y, then h/2 rows of interleaved UV, each row `pitch` bytes apart.
            for row in 0..h + h / 2 {
                out.extend_from_slice(std::slice::from_raw_parts(base.add(row * pitch), w));
            }
            self.context.Unmap(&self.staging[slot], 0);
            Ok(true)
        }
    }
}

/// Turns an HDR frame into a normal one: normal white becomes exactly full white, and brighter
/// highlights are limited to it while keeping their color.
struct Hdr {
    copy: ID3D11Texture2D,
    view: ID3D11ShaderResourceView,
    target: ID3D11RenderTargetView,
    vertex: ID3D11VertexShader,
    pixel: ID3D11PixelShader,
    white: ID3D11Buffer,
}

const HDR_SHADER: &str = "
Texture2D<float4> frame : register(t0);
cbuffer Settings : register(b0) { float white; float3 unused; };
float4 vertex(uint id : SV_VertexID) : SV_Position {
    // One triangle that covers the whole picture.
    return float4(id == 1 ? 3 : -1, id == 2 ? -3 : 1, 0, 1);
}
float4 pixel(float4 at : SV_Position) : SV_Target {
    float3 c = max(frame.Load(int3(at.xy, 0)).rgb / white, 0);
    c /= max(1, max(c.r, max(c.g, c.b)));
    float3 srgb = c <= 0.0031308 ? c * 12.92 : 1.055 * pow(c, 1 / 2.4) - 0.055;
    return float4(srgb, 1);
}";

impl Hdr {
    fn new(device: &ID3D11Device, size: (u32, u32), into: &ID3D11Texture2D, white: f32) -> Result<Self> {
        let failed = || windows::core::Error::from_hresult(windows::core::HRESULT(-1));
        unsafe {
            let copy = texture(device, size, HDR_FORMAT, D3D11_USAGE_DEFAULT, D3D11_BIND_SHADER_RESOURCE.0 as u32, 0)?;
            let (mut view, mut target, mut vertex, mut pixel, mut buffer) = (None, None, None, None, None);
            device.CreateShaderResourceView(&copy, None, Some(&mut view))?;
            device.CreateRenderTargetView(into, None, Some(&mut target))?;
            device.CreateVertexShader(&compile(s!("vertex"), s!("vs_4_0"))?, None, Some(&mut vertex))?;
            device.CreatePixelShader(&compile(s!("pixel"), s!("ps_4_0"))?, None, Some(&mut pixel))?;
            let settings = [white.max(0.1), 0.0, 0.0, 0.0];
            let desc = D3D11_BUFFER_DESC {
                ByteWidth: std::mem::size_of_val(&settings) as u32,
                Usage: D3D11_USAGE_IMMUTABLE,
                BindFlags: D3D11_BIND_CONSTANT_BUFFER.0 as u32,
                ..Default::default()
            };
            let data = D3D11_SUBRESOURCE_DATA { pSysMem: settings.as_ptr().cast(), ..Default::default() };
            device.CreateBuffer(&desc, Some(&data), Some(&mut buffer))?;
            Ok(Self {
                copy,
                view: view.ok_or_else(failed)?,
                target: target.ok_or_else(failed)?,
                vertex: vertex.ok_or_else(failed)?,
                pixel: pixel.ok_or_else(failed)?,
                white: buffer.ok_or_else(failed)?,
            })
        }
    }

    fn draw(&self, context: &ID3D11DeviceContext, frame: &ID3D11Texture2D, size: (u32, u32)) {
        unsafe {
            context.CopyResource(&self.copy, frame);
            context.IASetInputLayout(None);
            context.IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
            context.VSSetShader(&self.vertex, None);
            context.PSSetShader(&self.pixel, None);
            context.PSSetConstantBuffers(0, Some(&[Some(self.white.clone())]));
            context.PSSetShaderResources(0, Some(&[Some(self.view.clone())]));
            let area = D3D11_VIEWPORT { Width: size.0 as f32, Height: size.1 as f32, MaxDepth: 1.0, ..Default::default() };
            context.RSSetViewports(Some(&[area]));
            context.OMSetRenderTargets(Some(&[Some(self.target.clone())]), None);
            context.Draw(3, 0);
            // Release both, so the next steps can use the textures.
            context.OMSetRenderTargets(None, None);
            context.PSSetShaderResources(0, Some(&[None]));
        }
    }
}

fn compile(entry: PCSTR, version: PCSTR) -> Result<Vec<u8>> {
    let (mut code, mut errors): (Option<ID3DBlob>, Option<ID3DBlob>) = (None, None);
    unsafe {
        D3DCompile(
            HDR_SHADER.as_ptr().cast(),
            HDR_SHADER.len(),
            None,
            None,
            None,
            entry,
            version,
            D3DCOMPILE_OPTIMIZATION_LEVEL3,
            0,
            &mut code,
            Some(&mut errors),
        )?;
        let code = code.ok_or_else(|| windows::core::Error::from_hresult(windows::core::HRESULT(-1)))?;
        Ok(std::slice::from_raw_parts(code.GetBufferPointer().cast::<u8>(), code.GetBufferSize()).to_vec())
    }
}

fn texture(
    device: &ID3D11Device,
    size: (u32, u32),
    format: DXGI_FORMAT,
    usage: D3D11_USAGE,
    bind: u32,
    cpu: u32,
) -> Result<ID3D11Texture2D> {
    let desc = D3D11_TEXTURE2D_DESC {
        Width: size.0,
        Height: size.1,
        MipLevels: 1,
        ArraySize: 1,
        Format: format,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Usage: usage,
        BindFlags: bind,
        CPUAccessFlags: cpu,
        MiscFlags: 0,
    };
    let mut tex = None;
    unsafe { device.CreateTexture2D(&desc, None, Some(&mut tex))? };
    tex.ok_or_else(|| windows::core::Error::from_hresult(windows::core::HRESULT(-1)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::Foundation::HMODULE;
    use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_HARDWARE;

    /// Converts a made-up picture of one color and returns its (Y, U, V).
    fn convert(format: DXGI_FORMAT, pixel: &[u8], white: f32) -> (u8, u8, u8) {
        let (w, h) = (64u32, 64u32);
        unsafe {
            let (mut device, mut context) = (None, None);
            let flags = D3D11_CREATE_DEVICE_BGRA_SUPPORT;
            D3D11CreateDevice(None, D3D_DRIVER_TYPE_HARDWARE, HMODULE::default(), flags, None, D3D11_SDK_VERSION, Some(&mut device), None, Some(&mut context)).unwrap();
            let (device, context) = (device.unwrap(), context.unwrap());
            let frame = texture(&device, (w, h), format, D3D11_USAGE_DEFAULT, D3D11_BIND_SHADER_RESOURCE.0 as u32, 0).unwrap();
            let data = pixel.repeat((w * h) as usize);
            context.UpdateSubresource(&frame, 0, None, data.as_ptr().cast(), w * pixel.len() as u32, 0);
            let mut converter = Converter::new(&device, &context, format, (w, h), (w, h), white).unwrap();
            let mut out = Vec::new();
            converter.snapshot(&frame, &mut out).unwrap();
            let (y, uv) = ((w * h / 2 + w / 2) as usize, (w * h + w * h / 4 + w / 2) as usize);
            (out[y], out[uv], out[uv + 1])
        }
    }

    fn half(f: f32) -> [u8; 2] {
        let b = f.to_bits();
        if f == 0.0 { return [0, 0] }
        ((((b >> 23) as i32 - 112) as u16) << 10 | (b >> 13 & 0x3ff) as u16).to_le_bytes()
    }

    #[test]
    fn hdr_screen_looks_like_a_normal_one() {
        let hdr = |r: f32, g: f32, b: f32, white| convert(HDR_FORMAT, &[half(r), half(g), half(b), half(1.0)].concat(), white);
        let near = |a: (u8, u8, u8), b: (u8, u8, u8)| {
            assert!(a.0.abs_diff(b.0) <= 2 && a.1.abs_diff(b.1) <= 2 && a.2.abs_diff(b.2) <= 2, "{a:?} is not {b:?}")
        };
        let sdr = |b, g, r| convert(DXGI_FORMAT_B8G8R8A8_UNORM, &[b, g, r, 255], 1.0);
        // White at 240 nits (3.0) and 80 nits (1.0), and black.
        near(hdr(3.0, 3.0, 3.0, 3.0), sdr(255, 255, 255));
        near(hdr(1.0, 1.0, 1.0, 1.0), sdr(255, 255, 255));
        near(hdr(0.0, 0.0, 0.0, 3.0), sdr(0, 0, 0));
        // sRGB 128 is 0.2159 in linear light.
        near(hdr(0.6477, 0.6477, 0.6477, 3.0), sdr(128, 128, 128));
        near(hdr(3.0, 0.0, 0.0, 3.0), sdr(0, 0, 255));
        // A highlight four times brighter than white keeps its color.
        near(hdr(12.0, 0.0, 0.0, 3.0), sdr(0, 0, 255));
        near(hdr(12.0, 12.0, 12.0, 3.0), sdr(255, 255, 255));
    }
}
