//! Scales and converts captured frames on the GPU (the video processor, the same hardware
//! block used for video playback) and reads back only the small NV12 result.
//!
//! Every GPU resource is created once and reused, and read-back uses a ring of staging
//! textures that are read two frames later, so the CPU never waits on the GPU and the game's
//! GPU work is never stalled.

use windows::core::Interface;
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::Win32::Graphics::Dxgi::DXGI_ERROR_WAS_STILL_DRAWING;

type Result<T> = windows::core::Result<T>;

const RING: usize = 3;

pub struct Converter {
    src_size: (u32, u32),
    dst_size: (u32, u32),
    context: ID3D11DeviceContext,
    video_context: ID3D11VideoContext1,
    processor: ID3D11VideoProcessor,
    input_tex: ID3D11Texture2D,
    input_view: ID3D11VideoProcessorInputView,
    output_tex: ID3D11Texture2D,
    output_view: ID3D11VideoProcessorOutputView,
    staging: Vec<ID3D11Texture2D>,
    /// Timestamp (µs) of the frame each staging texture holds.
    staged_ts: [Option<u64>; RING],
    next: usize,
}

impl Converter {
    pub fn new(
        device: &ID3D11Device,
        context: &ID3D11DeviceContext,
        src_format: DXGI_FORMAT,
        src_size: (u32, u32),
        dst_size: (u32, u32),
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
                src_format,
                D3D11_USAGE_DEFAULT,
                (D3D11_BIND_RENDER_TARGET.0 | D3D11_BIND_SHADER_RESOURCE.0) as u32,
                0,
            )?;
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
            self.context.CopyResource(&self.input_tex, frame);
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
