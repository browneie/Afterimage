use anyhow::{Context, Result};
use std::{collections::HashMap, mem::ManuallyDrop};
use windows::{
    Graphics::DirectX::Direct3D11::IDirect3DDevice,
    Win32::{
        Foundation::{HMODULE, RECT},
        Graphics::{
            Direct3D::{D3D_DRIVER_TYPE_HARDWARE, D3D_FEATURE_LEVEL_11_0, D3D_FEATURE_LEVEL_11_1, Fxc::D3DCompile},
            Direct3D11::*,
            Dxgi::{Common::*, IDXGIDevice},
        },
        Media::MediaFoundation::*,
        System::WinRT::Direct3D11::CreateDirect3D11DeviceFromDXGIDevice,
    },
    core::{Interface, PCSTR},
};

#[derive(Clone)]
pub struct Gpu {
    pub device: ID3D11Device,
    pub context: ID3D11DeviceContext,
    pub manager: IMFDXGIDeviceManager,
    pub winrt: IDirect3DDevice,
    pub name: String,
}

pub fn compile(shader: &str, entry: PCSTR, target: PCSTR) -> Result<Vec<u8>> {
    unsafe {
        let mut code = None;
        D3DCompile(shader.as_ptr() as _, shader.len(), None, None, None, entry, target, 0, 0, &mut code, None).context("A shader can't be made")?;
        let code = code.context("Windows gave no shader")?;
        Ok(std::slice::from_raw_parts(code.GetBufferPointer() as *const u8, code.GetBufferSize()).to_vec())
    }
}

pub fn pack(high: u32, low: u32) -> u64 {
    (high as u64) << 32 | low as u64
}

impl Gpu {
    pub fn new() -> Result<Self> {
        unsafe {
            let (mut device, mut context) = (None, None);
            D3D11CreateDevice(
                None,
                D3D_DRIVER_TYPE_HARDWARE,
                HMODULE::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT | D3D11_CREATE_DEVICE_VIDEO_SUPPORT,
                Some(&[D3D_FEATURE_LEVEL_11_1, D3D_FEATURE_LEVEL_11_0]),
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                Some(&mut context),
            )
            .context("Couldn't open the graphics card")?;
            let (device, context) = (device.unwrap(), context.unwrap());
            let _ = device.cast::<ID3D11Multithread>()?.SetMultithreadProtected(true);
            let (mut token, mut manager) = (0, None);
            MFCreateDXGIDeviceManager(&mut token, &mut manager)?;
            let manager = manager.unwrap();
            manager.ResetDevice(&device, token)?;
            let dxgi: IDXGIDevice = device.cast()?;
            let name = String::from_utf16_lossy(&dxgi.GetAdapter()?.GetDesc()?.Description);
            let winrt = CreateDirect3D11DeviceFromDXGIDevice(&dxgi)?.cast()?;
            Ok(Self { device, context, manager, winrt, name: name.trim_end_matches('\0').into() })
        }
    }

    pub fn texture(&self, width: u32, height: u32, format: DXGI_FORMAT, staging: bool) -> Result<ID3D11Texture2D> {
        let desc = D3D11_TEXTURE2D_DESC {
            Width: width,
            Height: height,
            MipLevels: 1,
            ArraySize: 1,
            Format: format,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Usage: if staging { D3D11_USAGE_STAGING } else { D3D11_USAGE_DEFAULT },
            BindFlags: if staging { 0 } else { (D3D11_BIND_RENDER_TARGET.0 | D3D11_BIND_SHADER_RESOURCE.0) as u32 },
            CPUAccessFlags: if staging { D3D11_CPU_ACCESS_READ.0 as u32 } else { 0 },
            MiscFlags: 0,
        };
        let mut texture = None;
        unsafe { self.device.CreateTexture2D(&desc, None, Some(&mut texture))? };
        Ok(texture.unwrap())
    }

    /// Copies a texture's rows out of graphics memory, without the padding between them. NV12 has half as many again.
    pub fn read(&self, source: &ID3D11Texture2D, subresource: u32, staging: &ID3D11Texture2D) -> Result<Vec<u8>> {
        unsafe {
            let mut d = D3D11_TEXTURE2D_DESC::default();
            staging.GetDesc(&mut d);
            let (row, rows) = if d.Format == DXGI_FORMAT_NV12 { (d.Width, d.Height * 3 / 2) } else { (d.Width * 4, d.Height) };
            let area = D3D11_BOX { left: 0, top: 0, front: 0, right: d.Width, bottom: d.Height, back: 1 };
            self.context.CopySubresourceRegion(staging, 0, 0, 0, 0, source, subresource, Some(&area));
            let mut map = D3D11_MAPPED_SUBRESOURCE::default();
            self.context.Map(staging, 0, D3D11_MAP_READ, 0, Some(&mut map))?;
            let mut out = Vec::with_capacity((row * rows) as usize);
            for y in 0..rows as usize {
                let line = (map.pData as *const u8).add(y * map.RowPitch as usize);
                out.extend_from_slice(std::slice::from_raw_parts(line, row as usize));
            }
            self.context.Unmap(staging, 0);
            Ok(out)
        }
    }
}

impl Drop for Converter {
    fn drop(&mut self) {
        self.processor = None;
        unsafe {
            let _ = self.allocator.UninitializeSampleAllocator();
            // Graphics memory that's let go is only given back when the card gets its next commands.
            self.gpu.context.ClearState();
            self.gpu.context.Flush();
        }
    }
}

pub fn size_of(texture: &ID3D11Texture2D) -> (u32, u32) {
    let mut d = D3D11_TEXTURE2D_DESC::default();
    unsafe { texture.GetDesc(&mut d) };
    (d.Width, d.Height)
}

/// The texture inside a frame that's on its way to the encoder.
pub fn texture_in(sample: &IMFSample) -> Result<(ID3D11Texture2D, u32)> {
    unsafe {
        let buffer: IMFDXGIBuffer = sample.GetBufferByIndex(0)?.cast()?;
        let mut raw = std::ptr::null_mut();
        buffer.GetResource(&ID3D11Texture2D::IID, &mut raw)?;
        Ok((ID3D11Texture2D::from_raw(raw), buffer.GetSubresourceIndex()?))
    }
}

/// Scales the screen's picture and turns it into the NV12 colours encoders take, on the graphics card.
pub struct Converter {
    gpu: Gpu,
    device: ID3D11VideoDevice,
    context: ID3D11VideoContext1,
    allocator: IMFVideoSampleAllocatorEx,
    size: (u32, u32),
    processor: Option<Processor>,
}

struct Processor {
    input_size: (u32, u32),
    list: ID3D11VideoProcessorEnumerator,
    inner: ID3D11VideoProcessor,
    /// Windows reuses a few textures, so their views are kept. Each holds on to its texture, so an address stays unique.
    inputs: HashMap<usize, ID3D11VideoProcessorInputView>,
    outputs: HashMap<(usize, u32), ID3D11VideoProcessorOutputView>,
    /// For graphics cards that can't read the screen's textures directly: frames are copied here first.
    copy: Option<(ID3D11Texture2D, ID3D11VideoProcessorInputView)>,
}

impl Converter {
    pub fn new(gpu: &Gpu, width: u32, height: u32, fps: u32) -> Result<Self> {
        unsafe {
            let mut raw = std::ptr::null_mut();
            MFCreateVideoSampleAllocatorEx(&IMFVideoSampleAllocatorEx::IID, &mut raw)?;
            let allocator = IMFVideoSampleAllocatorEx::from_raw(raw);
            allocator.SetDirectXManager(&gpu.manager)?;
            let mut attributes = None;
            MFCreateAttributes(&mut attributes, 1)?;
            let attributes = attributes.unwrap();
            attributes.SetUINT32(&MF_SA_D3D11_BINDFLAGS, (D3D11_BIND_RENDER_TARGET.0 | D3D11_BIND_VIDEO_ENCODER.0) as u32)?;
            let kind = crate::encoder::video_type(&MFVideoFormat_NV12, width, height, fps)?;
            allocator.InitializeSampleAllocatorEx(4, 12, &attributes, &kind)?;
            Ok(Self {
                gpu: gpu.clone(),
                device: gpu.device.cast()?,
                context: gpu.context.cast()?,
                allocator,
                size: (width, height),
                processor: None,
            })
        }
    }

    fn processor(&mut self, input: (u32, u32)) -> Result<&mut Processor> {
        if self.processor.as_ref().is_none_or(|p| p.input_size != input) {
            let rate = DXGI_RATIONAL { Numerator: 60, Denominator: 1 };
            let desc = D3D11_VIDEO_PROCESSOR_CONTENT_DESC {
                InputFrameFormat: D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE,
                InputFrameRate: rate,
                InputWidth: input.0,
                InputHeight: input.1,
                OutputFrameRate: rate,
                OutputWidth: self.size.0,
                OutputHeight: self.size.1,
                Usage: D3D11_VIDEO_USAGE_OPTIMAL_SPEED,
            };
            unsafe {
                let list = self.device.CreateVideoProcessorEnumerator(&desc)?;
                let inner = self.device.CreateVideoProcessor(&list, 0)?;
                self.context.VideoProcessorSetStreamFrameFormat(&inner, 0, D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE);
                self.context.VideoProcessorSetStreamAutoProcessingMode(&inner, 0, false);
                self.context.VideoProcessorSetStreamColorSpace1(&inner, 0, DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709);
                let black = D3D11_VIDEO_COLOR {
                    Anonymous: D3D11_VIDEO_COLOR_0 { RGBA: D3D11_VIDEO_COLOR_RGBA { R: 0.0, G: 0.0, B: 0.0, A: 1.0 } },
                };
                self.context.VideoProcessorSetOutputBackgroundColor(&inner, false, &black);
                self.context.VideoProcessorSetOutputColorSpace1(&inner, DXGI_COLOR_SPACE_YCBCR_STUDIO_G22_LEFT_P709);
                self.processor = Some(Processor { input_size: input, list, inner, inputs: HashMap::new(), outputs: HashMap::new(), copy: None });
            }
        }
        Ok(self.processor.as_mut().unwrap())
    }

    /// None when the encoder still has every buffer. `content` is the part of the texture that has a picture.
    pub fn convert(&mut self, source: &ID3D11Texture2D, content: (u32, u32)) -> Result<Option<IMFSample>> {
        let Ok(sample) = (unsafe { self.allocator.AllocateSample() }) else { return Ok(None) };
        let (target, index) = texture_in(&sample)?;
        let (gpu, device, context, size) = (self.gpu.clone(), self.device.clone(), self.context.clone(), self.size);
        let p = self.processor(size_of(source))?;
        unsafe {
            let key = source.as_raw() as usize;
            if p.copy.is_none() && !p.inputs.contains_key(&key) {
                if p.inputs.len() >= 16 {
                    p.inputs.clear();
                }
                let desc = D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC {
                    FourCC: 0,
                    ViewDimension: D3D11_VPIV_DIMENSION_TEXTURE2D,
                    Anonymous: D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC_0 { Texture2D: D3D11_TEX2D_VPIV { MipSlice: 0, ArraySlice: 0 } },
                };
                let make = |texture: &ID3D11Texture2D| -> Result<_> {
                    let mut view = None;
                    device.CreateVideoProcessorInputView(texture, &p.list, &desc, Some(&mut view))?;
                    Ok(view.unwrap())
                };
                match make(source) {
                    Ok(view) => {
                        p.inputs.insert(key, view);
                    }
                    Err(_) => {
                        let copy = gpu.texture(p.input_size.0, p.input_size.1, DXGI_FORMAT_B8G8R8A8_UNORM, false)?;
                        let view = make(&copy)?;
                        p.copy = Some((copy, view));
                    }
                }
            }
            let input = match &p.copy {
                Some((copy, view)) => {
                    gpu.context.CopyResource(copy, source);
                    view.clone()
                }
                None => p.inputs[&key].clone(),
            };
            let out_key = (target.as_raw() as usize, index);
            if !p.outputs.contains_key(&out_key) {
                let mut d = D3D11_TEXTURE2D_DESC::default();
                target.GetDesc(&mut d);
                let desc = if d.ArraySize > 1 {
                    D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC {
                        ViewDimension: D3D11_VPOV_DIMENSION_TEXTURE2DARRAY,
                        Anonymous: D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC_0 {
                            Texture2DArray: D3D11_TEX2D_ARRAY_VPOV { MipSlice: 0, FirstArraySlice: index, ArraySize: 1 },
                        },
                    }
                } else {
                    D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC {
                        ViewDimension: D3D11_VPOV_DIMENSION_TEXTURE2D,
                        Anonymous: D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC_0 { Texture2D: D3D11_TEX2D_VPOV { MipSlice: 0 } },
                    }
                };
                let mut view = None;
                device.CreateVideoProcessorOutputView(&target, &p.list, &desc, Some(&mut view))?;
                p.outputs.insert(out_key, view.unwrap());
            }
            let (cw, ch) = (content.0.min(p.input_size.0), content.1.min(p.input_size.1));
            let scale = (size.0 as f64 / cw as f64).min(size.1 as f64 / ch as f64);
            let fit = |v: u32, max: u32| ((v as f64 * scale).round() as u32).min(max);
            let (w, h) = (fit(cw, size.0), fit(ch, size.1));
            let (x, y) = ((size.0 - w) / 2, (size.1 - h) / 2);
            let rect = |x, y, w, h| RECT { left: x as i32, top: y as i32, right: (x + w) as i32, bottom: (y + h) as i32 };
            context.VideoProcessorSetStreamSourceRect(&p.inner, 0, true, Some(&rect(0, 0, cw, ch)));
            context.VideoProcessorSetStreamDestRect(&p.inner, 0, true, Some(&rect(x, y, w, h)));
            context.VideoProcessorSetOutputTargetRect(&p.inner, true, Some(&rect(0, 0, size.0, size.1)));
            let mut stream = D3D11_VIDEO_PROCESSOR_STREAM {
                Enable: true.into(),
                pInputSurface: ManuallyDrop::new(Some(input)),
                ..Default::default()
            };
            let done = context.VideoProcessorBlt(&p.inner, &p.outputs[&out_key], 0, std::slice::from_ref(&stream));
            ManuallyDrop::drop(&mut stream.pInputSurface);
            done?;
        }
        Ok(Some(sample))
    }
}
