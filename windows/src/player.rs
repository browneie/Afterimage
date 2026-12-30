use crate::{encoder::start_media_foundation, gpu::Gpu, media::SECOND, system::Shared};
use anyhow::{Context, Result};
use std::{
    path::Path,
    sync::{Arc, Mutex},
};
use windows::{
    Win32::{
        Foundation::{RECT, S_OK},
        Graphics::{Direct3D11::ID3D11Texture2D, Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM},
        Media::MediaFoundation::*,
        System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance},
    },
    core::{BSTR, Interface, implement},
};

#[derive(Default)]
struct Events {
    loaded: bool,
    error: Option<String>,
}

#[implement(IMFMediaEngineNotify)]
struct Notify(Arc<Mutex<Events>>);

impl IMFMediaEngineNotify_Impl for Notify_Impl {
    fn EventNotify(&self, event: u32, kind: usize, code: u32) -> windows::core::Result<()> {
        let mut e = self.0.lock().unwrap();
        match MF_MEDIA_ENGINE_EVENT(event as i32) {
            MF_MEDIA_ENGINE_EVENT_LOADEDMETADATA => e.loaded = true,
            MF_MEDIA_ENGINE_EVENT_ERROR if kind as i32 == MF_MEDIA_ENGINE_ERR_SRC_NOT_SUPPORTED.0 => {
                e.error = Some(format!(
                    "Windows can't play this clip (0x{code:08X}). HEVC clips need the HEVC Video Extensions from the Microsoft Store."
                ));
            }
            MF_MEDIA_ENGINE_EVENT_ERROR => e.error = Some(format!("Couldn't play this clip (error {kind}, 0x{code:08X}).")),
            _ => {}
        }
        Ok(())
    }
}

/// Plays a clip with the part of Windows that Media Player and Edge use, and hands its pictures over one by one.
pub struct Player {
    gpu: Gpu,
    engine: IMFMediaEngine,
    events: Arc<Mutex<Events>>,
    target: Option<(Shared<ID3D11Texture2D>, Shared<ID3D11Texture2D>, u32, u32)>,
    max: (u32, u32),
    last: i64,
    pub shown: u64,
}

impl Player {
    pub fn open(path: &Path, max: (u32, u32)) -> Result<Self> {
        start_media_foundation()?;
        let gpu = Gpu::new()?;
        let events = Arc::new(Mutex::new(Events::default()));
        unsafe {
            let mut a = None;
            MFCreateAttributes(&mut a, 3)?;
            let a = a.unwrap();
            let notify: IMFMediaEngineNotify = Notify(events.clone()).into();
            a.SetUnknown(&MF_MEDIA_ENGINE_CALLBACK, &notify)?;
            a.SetUnknown(&MF_MEDIA_ENGINE_DXGI_MANAGER, &gpu.manager)?;
            a.SetUINT32(&MF_MEDIA_ENGINE_VIDEO_OUTPUT_FORMAT, DXGI_FORMAT_B8G8R8A8_UNORM.0 as u32)?;
            let factory: IMFMediaEngineClassFactory = CoCreateInstance(&CLSID_MFMediaEngineClassFactory, None, CLSCTX_INPROC_SERVER)?;
            let engine = factory.CreateInstance(0, &a).context("Windows' player isn't available")?;
            engine.SetSource(&BSTR::from(path.to_string_lossy().as_ref()))?;
            Ok(Self { gpu, engine, events, target: None, max, last: -1, shown: 0 })
        }
    }

    pub fn error(&self) -> Option<String> {
        self.events.lock().unwrap().error.clone()
    }

    pub fn ended(&self) -> bool {
        unsafe { self.engine.IsEnded().as_bool() }
    }

    pub fn playing(&self) -> bool {
        unsafe { !self.engine.IsPaused().as_bool() && !self.ended() }
    }

    pub fn play(&self) {
        let _ = unsafe { self.engine.Play() };
    }

    pub fn pause(&self) {
        let _ = unsafe { self.engine.Pause() };
    }

    pub fn position(&self) -> f64 {
        unsafe { self.engine.GetCurrentTime() }
    }

    pub fn seek(&self, seconds: f64) -> Result<()> {
        unsafe { self.engine.SetCurrentTime(seconds.max(0.0)).context("Couldn't move to that moment") }
    }

    /// One frame on or back while paused. Windows ignores `seek` for a move that small.
    pub fn step(&self, forward: bool) -> Result<()> {
        unsafe { self.engine.cast::<IMFMediaEngineEx>()?.FrameStep(forward).context("Couldn't go to the next frame") }
    }

    /// Still on its way to another moment. A picture can come before that's over.
    pub fn seeking(&self) -> bool {
        unsafe { self.engine.IsSeeking().as_bool() }
    }

    /// When the last picture belongs, in seconds, by the picture's own time.
    pub fn picture_time(&self) -> f64 {
        self.last as f64 / SECOND as f64
    }

    /// A new picture as BGRA pixels with its size, when there is one.
    pub fn frame(&mut self) -> Result<Option<(Vec<u8>, u32, u32)>> {
        if !self.events.lock().unwrap().loaded {
            return Ok(None);
        }
        unsafe {
            if self.target.is_none() {
                let (mut w, mut h) = (0, 0);
                self.engine.GetNativeVideoSize(Some(&mut w), Some(&mut h))?;
                if w == 0 || h == 0 {
                    return Ok(None);
                }
                let scale = 1f64.min(self.max.0 as f64 / w as f64).min(self.max.1 as f64 / h as f64);
                let (w, h) = (((w as f64 * scale) as u32).max(2), ((h as f64 * scale) as u32).max(2));
                let make = |staging| self.gpu.texture(w, h, DXGI_FORMAT_B8G8R8A8_UNORM, staging).map(Shared);
                self.target = Some((make(false)?, make(true)?, w, h));
            }
            let (target, staging, w, h) = self.target.as_ref().unwrap();
            // Called this way because the bindings hide S_FALSE, which means there's no new picture.
            let mut time = 0;
            let new = (self.engine.vtable().OnVideoStreamTick)(self.engine.as_raw(), &mut time);
            if new != S_OK || time == self.last {
                return Ok(None);
            }
            self.last = time;
            let whole = RECT { left: 0, top: 0, right: *w as i32, bottom: *h as i32 };
            self.engine.TransferVideoFrame(&target.0, None, &whole, None)?;
            self.shown += 1;
            let mut pixels = self.gpu.read(target, 0, staging)?;
            // Video has no transparency, but the player leaves that byte empty.
            pixels.iter_mut().skip(3).step_by(4).for_each(|a| *a = 255);
            Ok(Some((pixels, *w, *h)))
        }
    }
}

impl Drop for Player {
    fn drop(&mut self) {
        let _ = unsafe { self.engine.Shutdown() };
    }
}
