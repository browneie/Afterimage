/// A pointer's picture as BGRA: the part that's laid over the screen, and the part that inverts what's under it, if it has one.
/// `kind` is Windows' DXGI_OUTDUPL_POINTER_SHAPE_TYPE. None when there's less data than its size says.
fn pointer_picture(kind: u32, width: usize, height: usize, pitch: usize, data: &[u8]) -> Option<(Vec<u8>, Option<Vec<u8>>)> {
    let (mut over, mut invert) = (vec![0; width * height * 4], vec![0; width * height * 4]);
    let mut inverts = false;
    for (i, (over, invert)) in over.as_chunks_mut::<4>().0.iter_mut().zip(invert.as_chunks_mut::<4>().0).enumerate() {
        let (x, y) = (i % width, i / width);
        // Black and white: one bit for each dot in a mask to AND with, and below it one to XOR with.
        if kind == 1 {
            let bit = |row: usize| Some(data.get(row * pitch + x / 8)? >> (7 - x % 8) & 1);
            match (bit(y)?, bit(y + height)?) {
                (0, xor) => *over = [xor * 255, xor * 255, xor * 255, 255],
                (_, 1) => (*invert, inverts) = ([255; 4], true),
                _ => {}
            }
            continue;
        }
        let at = y * pitch + x * 4;
        let dot: [u8; 4] = data.get(at..at + 4)?.try_into().ok()?;
        match (kind, dot) {
            (2, dot) => *over = dot,
            (_, [b, g, r, 0]) => *over = [b, g, r, 255],
            (_, [0, 0, 0, _]) => {}
            (_, [b, g, r, _]) => (*invert, inverts) = ([b, g, r, 255], true),
        }
    }
    Some((over, inverts.then_some(invert)))
}

#[cfg(windows)]
mod screen {
    use super::*;
    use crate::{gpu::{Gpu, compile, size_of}, system::{Shared, from_counter, now}};
    use anyhow::{Context, Result, bail, ensure};
    use std::{sync::Mutex, time::{Duration, Instant}};
    use windows::{
        Win32::Graphics::{
            Direct3D::D3D11_PRIMITIVE_TOPOLOGY_TRIANGLESTRIP,
            Direct3D11::*,
            Dxgi::{Common::*, *},
            Gdi::HMONITOR,
        },
        core::{Interface, s},
    };

    /// The newest picture of the screen that's recorded, for screenshots: Windows lets a program copy a screen only once at a time.
    static NEWEST: Mutex<Option<Shared<(HMONITOR, Gpu, ID3D11Texture2D)>>> = Mutex::new(None);

    pub fn newest(monitor: HMONITOR) -> Option<Result<(Vec<u8>, u32, u32)>> {
        let (gpu, picture) = NEWEST.lock().unwrap().as_ref().filter(|n| n.0.0 == monitor).map(|n| (n.0.1.clone(), n.0.2.clone()))?;
        let (w, h) = size_of(&picture);
        Some(gpu.texture(w, h, DXGI_FORMAT_B8G8R8A8_UNORM, true).and_then(|t| gpu.read(&picture, 0, &t)).map(|p| (p, w, h)))
    }

    pub fn output_of(gpu: &Gpu, monitor: HMONITOR) -> Result<IDXGIOutput1> {
        unsafe {
            let adapter = gpu.device.cast::<IDXGIDevice>()?.GetAdapter()?;
            let mut outputs = (0..).map_while(|i| adapter.EnumOutputs(i).ok());
            let output = outputs.find(|o| o.GetDesc().is_ok_and(|d| d.Monitor == monitor)).context("the screen is on another graphics card")?;
            let turned = output.GetDesc()?.Rotation;
            ensure!(turned == DXGI_MODE_ROTATION_IDENTITY || turned == DXGI_MODE_ROTATION_UNSPECIFIED, "the screen is rotated");
            Ok(output.cast()?)
        }
    }

    /// Copies a screen with Desktop Duplication. While Windows.Graphics.Capture runs, Windows stops showing the mouse pointer over
    /// some full-screen games. This doesn't do that, but leaves the pointer out of the picture, so it's drawn in here.
    pub struct Duplicator {
        gpu: Gpu,
        monitor: HMONITOR,
        output: IDXGIOutput1,
        copy: Option<IDXGIOutputDuplication>,
        /// When copying stopped, and when to try again.
        lost: Option<(Instant, Instant)>,
        frame: Option<IDXGIResource>,
        own: Option<ID3D11Texture2D>,
        pointer: Option<Pointer>,
        at: Option<(i32, i32)>,
        quick: u32,
    }

    // It's made on one thread and then used only on another.
    unsafe impl Send for Duplicator {}

    impl Duplicator {
        pub fn new(gpu: &Gpu, monitor: HMONITOR, pointer: bool) -> Result<Self> {
            let output = output_of(gpu, monitor)?;
            let copy = unsafe { output.DuplicateOutput(&gpu.device)? };
            let pointer = pointer.then(|| Pointer::new(gpu)).transpose()?;
            Ok(Self { gpu: gpu.clone(), monitor, output, copy: Some(copy), lost: None, frame: None, own: None, pointer, at: None, quick: 0 })
        }

        pub fn size(&self) -> Result<(u32, u32)> {
            let r = unsafe { self.output.GetDesc()? }.DesktopCoordinates;
            Ok(((r.right - r.left) as u32, (r.bottom - r.top) as u32))
        }

        /// Copying stops when the screen changes its resolution, and on the lock screen and Windows' questions.
        fn open_again(&mut self) -> Result<()> {
            let (since, retry) = *self.lost.get_or_insert_with(|| (Instant::now(), Instant::now()));
            if Instant::now() < retry {
                std::thread::sleep(Duration::from_millis(20));
                return Ok(());
            }
            self.lost = Some((since, Instant::now() + Duration::from_millis(250)));
            match output_of(&self.gpu, self.monitor) {
                Ok(output) => self.output = output,
                Err(e) if since.elapsed() > Duration::from_secs(5) => return Err(e),
                Err(_) => return Ok(()),
            }
            match unsafe { self.output.DuplicateOutput(&self.gpu.device) } {
                Ok(copy) => (self.copy, self.lost) = (Some(copy), None),
                Err(e) if e.code() == DXGI_ERROR_UNSUPPORTED => bail!(e),
                Err(_) => {}
            }
            Ok(())
        }

        /// Waits for the screen's next refresh. Gives the time of its picture if that changed, which `picture` then copies.
        pub fn next(&mut self) -> Result<Option<i64>> {
            self.release();
            let Some(copy) = self.copy.clone() else {
                self.open_again()?;
                return Ok(None);
            };
            // Waiting for the picture itself would hold up the encoder, which uses the same device.
            let started = Instant::now();
            let waited = unsafe { self.output.WaitForVBlank() }.is_ok() && started.elapsed() > Duration::from_micros(500);
            // A screen that's asleep doesn't wait at all.
            self.quick = if waited { 0 } else { self.quick + 1 };
            if self.quick > 2 {
                std::thread::sleep(Duration::from_millis(10));
            }
            let (mut info, mut frame) = Default::default();
            match unsafe { copy.AcquireNextFrame(0, &mut info, &mut frame) } {
                Ok(()) => self.frame = frame,
                Err(e) if e.code() == DXGI_ERROR_WAIT_TIMEOUT => return Ok(None),
                Err(_) => {
                    self.copy = None;
                    return Ok(None);
                }
            }
            let mut moved = false;
            if let Some(pointer) = &mut self.pointer {
                if info.LastMouseUpdateTime != 0 {
                    let p = info.PointerPosition;
                    let at = p.Visible.as_bool().then_some((p.Position.x, p.Position.y));
                    moved = at.is_some() || self.at.is_some();
                    self.at = at;
                }
                if info.PointerShapeBufferSize > 0 {
                    let mut data = vec![0u8; info.PointerShapeBufferSize as usize];
                    let (mut used, mut shape) = (0, DXGI_OUTDUPL_POINTER_SHAPE_INFO::default());
                    unsafe { copy.GetFramePointerShape(data.len() as u32, data.as_mut_ptr() as _, &mut used, &mut shape)? };
                    pointer.change(&shape, &data)?;
                    moved = true;
                }
            }
            Ok(match (info.LastPresentTime, info.LastMouseUpdateTime) {
                (0, _) if !moved => None,
                (0, 0) => Some(now()),
                (0, time) | (time, _) => Some(from_counter(time)),
            })
        }

        /// The picture `next` found, with the pointer on it.
        pub fn picture(&mut self) -> Result<&ID3D11Texture2D> {
            let from: ID3D11Texture2D = self.frame.as_ref().context("There's no picture")?.cast()?;
            let size = size_of(&from);
            let new = self.own.as_ref().is_none_or(|o| size_of(o) != size);
            if new {
                self.own = Some(self.gpu.texture(size.0, size.1, DXGI_FORMAT_B8G8R8A8_UNORM, false)?);
            }
            let own = self.own.as_ref().unwrap();
            unsafe { self.gpu.context.CopyResource(own, &from) };
            if let (Some(pointer), Some(at)) = (&self.pointer, self.at) {
                pointer.draw(own, at)?;
            }
            if new {
                *NEWEST.lock().unwrap() = Some(Shared((self.monitor, self.gpu.clone(), own.clone())));
            }
            Ok(own)
        }

        pub fn release(&mut self) {
            if let (Some(_), Some(copy)) = (self.frame.take(), &self.copy) {
                let _ = unsafe { copy.ReleaseFrame() };
            }
        }
    }

    impl Drop for Duplicator {
        fn drop(&mut self) {
            self.release();
            NEWEST.lock().unwrap().take_if(|n| Some(&n.0.2) == self.own.as_ref());
        }
    }

    const SHADER: &str = "
        Texture2D tex : register(t0);
        float4 vs(uint id : SV_VertexID, out float2 at : TEXCOORD0) : SV_Position
        {
            uint w, h;
            tex.GetDimensions(w, h);
            float2 corner = float2(id & 1, id >> 1);
            at = corner * float2(w, h);
            return float4(corner.x * 2 - 1, 1 - corner.y * 2, 0, 1);
        }
        float4 ps(float4 pos : SV_Position, float2 at : TEXCOORD0) : SV_Target { return tex.Load(int3(at, 0)); }";

    struct Pointer {
        gpu: Gpu,
        vertex: ID3D11VertexShader,
        pixel: ID3D11PixelShader,
        raster: ID3D11RasterizerState,
        over: ID3D11BlendState,
        invert: ID3D11BlendState,
        size: (u32, u32),
        parts: Vec<(ID3D11ShaderResourceView, bool)>,
    }

    impl Pointer {
        fn new(gpu: &Gpu) -> Result<Self> {
            let (mut vertex, mut pixel, mut raster) = (None, None, None);
            let blend = |from, to| -> Result<_> {
                let mut desc = D3D11_BLEND_DESC::default();
                desc.RenderTarget[0] = D3D11_RENDER_TARGET_BLEND_DESC {
                    BlendEnable: true.into(),
                    SrcBlend: from,
                    DestBlend: to,
                    BlendOp: D3D11_BLEND_OP_ADD,
                    SrcBlendAlpha: D3D11_BLEND_ZERO,
                    DestBlendAlpha: D3D11_BLEND_ONE,
                    BlendOpAlpha: D3D11_BLEND_OP_ADD,
                    RenderTargetWriteMask: D3D11_COLOR_WRITE_ENABLE_ALL.0 as u8,
                };
                let mut state = None;
                unsafe { gpu.device.CreateBlendState(&desc, Some(&mut state))? };
                Ok(state.unwrap())
            };
            unsafe {
                gpu.device.CreateVertexShader(&compile(SHADER, s!("vs"), s!("vs_4_0"))?, None, Some(&mut vertex))?;
                gpu.device.CreatePixelShader(&compile(SHADER, s!("ps"), s!("ps_4_0"))?, None, Some(&mut pixel))?;
                let desc = D3D11_RASTERIZER_DESC { FillMode: D3D11_FILL_SOLID, CullMode: D3D11_CULL_NONE, ..Default::default() };
                gpu.device.CreateRasterizerState(&desc, Some(&mut raster))?;
            }
            Ok(Self {
                gpu: gpu.clone(),
                vertex: vertex.unwrap(),
                pixel: pixel.unwrap(),
                raster: raster.unwrap(),
                over: blend(D3D11_BLEND_SRC_ALPHA, D3D11_BLEND_INV_SRC_ALPHA)?,
                // White turns the screen into its opposite, black leaves it as it is.
                invert: blend(D3D11_BLEND_INV_DEST_COLOR, D3D11_BLEND_INV_SRC_COLOR)?,
                size: (0, 0),
                parts: Vec::new(),
            })
        }

        fn change(&mut self, shape: &DXGI_OUTDUPL_POINTER_SHAPE_INFO, data: &[u8]) -> Result<()> {
            let (w, h) = (shape.Width, if shape.Type == 1 { shape.Height / 2 } else { shape.Height });
            self.parts.clear();
            if w == 0 || h == 0 {
                return Ok(());
            }
            let (over, invert) = pointer_picture(shape.Type, w as usize, h as usize, shape.Pitch as usize, data).context("Windows gave half a mouse pointer")?;
            self.size = (w, h);
            for (pixels, inverts) in [(Some(over), false), (invert, true)] {
                let Some(pixels) = pixels else { continue };
                let texture = self.gpu.texture(w, h, DXGI_FORMAT_B8G8R8A8_UNORM, false)?;
                let mut view = None;
                unsafe {
                    self.gpu.context.UpdateSubresource(&texture, 0, None, pixels.as_ptr() as _, w * 4, 0);
                    self.gpu.device.CreateShaderResourceView(&texture, None, Some(&mut view))?;
                }
                self.parts.push((view.unwrap(), inverts));
            }
            Ok(())
        }

        fn draw(&self, to: &ID3D11Texture2D, at: (i32, i32)) -> Result<()> {
            let mut target = None;
            unsafe {
                self.gpu.device.CreateRenderTargetView(to, None, Some(&mut target))?;
                let c = &self.gpu.context;
                // The encoder uses the same device, and mustn't get in between.
                let lock: ID3D11Multithread = c.cast()?;
                lock.Enter();
                c.OMSetRenderTargets(Some(&[target]), None);
                let (x, y, w, h) = (at.0 as f32, at.1 as f32, self.size.0 as f32, self.size.1 as f32);
                c.RSSetViewports(Some(&[D3D11_VIEWPORT { TopLeftX: x, TopLeftY: y, Width: w, Height: h, MaxDepth: 1.0, ..Default::default() }]));
                c.RSSetState(&self.raster);
                c.IASetInputLayout(None);
                c.IASetPrimitiveTopology(D3D11_PRIMITIVE_TOPOLOGY_TRIANGLESTRIP);
                c.VSSetShader(&self.vertex, None);
                c.PSSetShader(&self.pixel, None);
                for (view, inverts) in &self.parts {
                    c.VSSetShaderResources(0, Some(&[Some(view.clone())]));
                    c.PSSetShaderResources(0, Some(&[Some(view.clone())]));
                    c.OMSetBlendState(if *inverts { &self.invert } else { &self.over }, None, u32::MAX);
                    c.Draw(4, 0);
                }
                c.VSSetShaderResources(0, Some(&[None]));
                c.PSSetShaderResources(0, Some(&[None]));
                c.OMSetBlendState(None, None, u32::MAX);
                c.OMSetRenderTargets(None, None);
                lock.Leave();
            }
            Ok(())
        }
    }

    #[cfg(test)]
    pub fn try_shader() -> Result<()> {
        compile(SHADER, s!("vs"), s!("vs_4_0"))?;
        compile(SHADER, s!("ps"), s!("ps_4_0"))?;
        Ok(())
    }

    /// Draws a pointer that's half red and half inverting on a blue picture, partly over its edge, for the test.
    pub fn try_pointer() -> Result<()> {
        let gpu = Gpu::new()?;
        let to = gpu.texture(64, 64, DXGI_FORMAT_B8G8R8A8_UNORM, false)?;
        let blue: Vec<u8> = [255u8, 0, 0, 255].repeat(64 * 64);
        unsafe { gpu.context.UpdateSubresource(&to, 0, None, blue.as_ptr() as _, 64 * 4, 0) };
        let mut pointer = Pointer::new(&gpu)?;
        let shape = DXGI_OUTDUPL_POINTER_SHAPE_INFO { Type: 4, Width: 16, Height: 16, Pitch: 64, ..Default::default() };
        let data: Vec<u8> = (0..256).flat_map(|i| if i % 16 < 8 { [0, 0, 255, 0] } else { [255; 4] }).collect();
        pointer.change(&shape, &data)?;
        pointer.draw(&to, (10, 20))?;
        pointer.draw(&to, (-12, -4))?;
        let pixels = gpu.read(&to, 0, &gpu.texture(64, 64, DXGI_FORMAT_B8G8R8A8_UNORM, true)?)?;
        for (x, y, color) in [(12, 22, [0, 0, 255]), (22, 22, [0, 255, 255]), (25, 35, [0, 255, 255]), (26, 22, [255, 0, 0]), (12, 36, [255, 0, 0]), (2, 2, [0, 255, 255])] {
            let at = (y * 64 + x) * 4;
            ensure!(pixels[at..at + 3] == color, "the pointer is drawn wrong at {x}, {y}: {:?}", &pixels[at..at + 3]);
        }
        Ok(())
    }
}

#[cfg(windows)]
pub use screen::{Duplicator, newest, output_of, try_pointer};

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(windows)]
    #[test]
    #[ignore = "needs a graphics card"]
    fn the_pointer_is_drawn() {
        try_pointer().unwrap();
    }

    #[cfg(windows)]
    #[test]
    fn the_shader_compiles() {
        screen::try_shader().unwrap();
    }

    #[test]
    fn every_kind_of_pointer_is_read() {
        // Black, white, see-through and inverting, in rows with padding.
        let (over, invert) = pointer_picture(1, 4, 1, 2, &[0b0011_0000, 9, 0b0101_0000, 9]).unwrap();
        assert_eq!(over, [0, 0, 0, 255, 255, 255, 255, 255, 0, 0, 0, 0, 0, 0, 0, 0]);
        assert_eq!(invert.unwrap()[8..], [0, 0, 0, 0, 255, 255, 255, 255]);
        assert_eq!(pointer_picture(2, 1, 2, 5, &[1, 2, 3, 4, 9, 5, 6, 7, 8]).unwrap(), (vec![1, 2, 3, 4, 5, 6, 7, 8], None));
        let (over, invert) = pointer_picture(4, 3, 1, 12, &[1, 2, 3, 0, 0, 0, 0, 255, 7, 8, 9, 255]).unwrap();
        assert_eq!(over, [1, 2, 3, 255, 0, 0, 0, 0, 0, 0, 0, 0]);
        assert_eq!(invert.unwrap()[8..], [7, 8, 9, 255]);
        assert!(pointer_picture(2, 2, 2, 8, &[0; 12]).is_none() && pointer_picture(1, 8, 2, 1, &[0; 3]).is_none());
    }
}
