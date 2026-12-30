use crate::{
    duplication::{self, Duplicator, output_of},
    encoder::Encoder,
    gpu::{Converter, Gpu, size_of},
    obs::{Frames, Hook},
    media::{Codec, Frame, Quality, SECOND, VideoConfig, bitrate},
    settings::Effort,
    system::{self, Shared, now},
};
use anyhow::{Context, Result, bail, ensure};
use std::{
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering::Relaxed},
        mpsc,
    },
    time::{Duration, Instant},
};
use windows::{
    Foundation::{TimeSpan, TypedEventHandler},
    Graphics::{
        Capture::{Direct3D11CaptureFrame, Direct3D11CaptureFramePool, GraphicsCaptureAccess, GraphicsCaptureAccessKind, GraphicsCaptureItem, GraphicsCaptureSession},
        DirectX::DirectXPixelFormat,
        SizeInt32,
    },
    Win32::{
        Foundation::{HWND, ERROR_BROKEN_PIPE},
        Graphics::{
            Direct3D11::{D3D11_TEXTURE2D_DESC, ID3D11Texture2D},
            Dxgi::{Common::*, DXGI_ERROR_WAIT_TIMEOUT},
            Gdi::{HMONITOR, MONITOR_DEFAULTTONEAREST, MonitorFromWindow},
        },
        System::Threading::{GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_ABOVE_NORMAL},
        System::WinRT::{Direct3D11::IDirect3DDxgiInterfaceAccess, Graphics::Capture::IGraphicsCaptureItemInterop},
    },
    core::{Interface, factory},
};

/// Asks Windows to leave out the yellow border around a screen that's captured. The answer isn't waited for.
pub fn ask_for_no_border() {
    let _ = GraphicsCaptureAccess::RequestAccessAsync(GraphicsCaptureAccessKind::Borderless);
}

#[derive(Clone, Copy)]
pub enum Target {
    Screen(HMONITOR),
    Window(HWND),
}

pub fn item_for(target: Target) -> Result<GraphicsCaptureItem> {
    let interop = factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>()?;
    let mut tries = 1;
    loop {
        let item = unsafe {
            match target {
                Target::Screen(m) => interop.CreateForMonitor(m),
                Target::Window(w) => interop.CreateForWindow(w),
            }
        };
        match item {
            // Windows' capture service sometimes drops its connection. Asking again a moment later works.
            Err(e) if e.code() == ERROR_BROKEN_PIPE.to_hresult() && tries < 4 => {
                std::thread::sleep(Duration::from_millis(400 * tries));
                tries += 1;
            }
            item => return item.context("Windows doesn't let this be captured"),
        }
    }
}

fn texture(frame: &Direct3D11CaptureFrame) -> Result<ID3D11Texture2D> {
    let access: IDirect3DDxgiInterfaceAccess = frame.Surface()?.cast()?;
    Ok(unsafe { access.GetInterface()? })
}

struct Source {
    pool: Direct3D11CaptureFramePool,
    session: GraphicsCaptureSession,
    arrived: i64,
}

impl Source {
    fn start(gpu: &Gpu, item: &GraphicsCaptureItem, fps: u32, pointer: bool, on_frame: impl Fn(&Direct3D11CaptureFramePool) + Send + 'static) -> Result<Self> {
        let size = item.Size()?;
        let pool = Direct3D11CaptureFramePool::CreateFreeThreaded(&gpu.winrt, DirectXPixelFormat::B8G8R8A8UIntNormalized, 3, size)?;
        let arrived = pool.FrameArrived(&TypedEventHandler::new(move |pool: windows::core::Ref<Direct3D11CaptureFramePool>, _| {
            if let Some(p) = pool.as_ref() {
                on_frame(p);
            }
            Ok(())
        }))?;
        let session = pool.CreateCaptureSession(item)?;
        // These need newer versions of Windows. Without them there's a yellow border, or more frames than needed.
        let _ = session.SetIsBorderRequired(false);
        let _ = session.SetIsCursorCaptureEnabled(pointer);
        let _ = session.SetMinUpdateInterval(TimeSpan { Duration: SECOND / fps as i64 * 3 / 4 });
        session.StartCapture()?;
        Ok(Self { pool, session, arrived })
    }
}

impl Drop for Source {
    fn drop(&mut self) {
        // The handler holds on to everything that turns frames into video.
        let _ = self.pool.RemoveFrameArrived(self.arrived);
        let _ = self.session.Close();
        let _ = self.pool.Close();
    }
}

struct Work {
    converter: Shared<Converter>,
    encoder: Option<Encoder>,
    size: SizeInt32,
    next: i64,
    failed: bool,
}

#[derive(Default)]
pub struct Counts {
    pub arrived: AtomicU64,
    pub kept: AtomicU64,
    pub no_buffer: AtomicU64,
    /// Filled only when `Options::measure` is on.
    pub timings: Mutex<Vec<Timing>>,
}

/// What one kept frame cost.
pub struct Timing {
    pub pts: i64,
    pub convert: Duration,
    pub submit: Duration,
    /// When the encoder had it.
    pub submitted: i64,
}

/// What pictures come from.
enum From {
    Windows { _source: Source, _item: GraphicsCaptureItem },
    /// A thread that asks a hooked game or a screen for them.
    Thread(Arc<AtomicBool>, Option<std::thread::JoinHandle<()>>),
}

impl Drop for From {
    fn drop(&mut self) {
        if let From::Thread(stop, thread) = self {
            stop.store(true, Relaxed);
            if let Some(t) = thread.take() {
                let _ = t.join();
            }
        }
    }
}

/// Records a screen: capture, conversion and encoding all stay on the graphics card.
// shortcut: each start costs one picture's worth of graphics memory that Windows keeps until the program ends
// (electron/electron issue 55180 has the same). Worth another way of capturing if people start and stop a lot.
pub struct Capture {
    source: Option<From>,
    work: Arc<Mutex<Work>>,
    pub counts: Arc<Counts>,
    pub info: String,
    pub config: Arc<VideoConfig>,
}

pub struct Options {
    pub target: Shared<Target>,
    /// A game that's recorded instead of the target.
    pub game: Option<Arc<Hook>>,
    pub fps: u32,
    pub codec: Codec,
    /// The picture is made smaller when the screen is taller than this.
    pub max_height: u32,
    pub quality: Quality,
    /// In Mbps. 0 follows the quality.
    pub bitrate: u32,
    pub effort: Effort,
    /// Whether the mouse pointer is in the picture.
    pub pointer: bool,
    pub measure: bool,
}

impl Capture {
    pub fn start(
        o: &Options,
        key: Arc<AtomicBool>,
        on_frame: impl Fn(Frame) + Send + Sync + 'static,
        on_error: impl Fn(String) + Send + Sync + 'static,
    ) -> Result<Self> {
        let on_error = Arc::new(on_error);
        let gpu = Gpu::new()?;
        let mut frames = o.game.clone().map(|h| Frames::open(&gpu, h, o.fps)).transpose()?;
        // Windows' newer way of capturing makes it stop showing the mouse pointer over some full-screen games.
        let filled = match o.target.0 {
            _ if frames.is_some() => None,
            Target::Screen(m) => Some(m),
            Target::Window(w) => system::fills_screen(w).then(|| unsafe { MonitorFromWindow(w, MONITOR_DEFAULTTONEAREST) }),
        };
        let (mut screen, mut why) = (None, String::new());
        if let Some(monitor) = filled {
            match Duplicator::new(&gpu, monitor, o.pointer) {
                Ok(d) => screen = Some((d, monitor)),
                Err(e) => why = format!(", without desktop duplication: {e:#}"),
            }
        }
        let target = screen.as_ref().map_or(o.target.0, |s| Target::Screen(s.1));
        let item = if frames.is_some() { None } else { Some(item_for(target)?) };
        let duplicated = screen.as_ref().map(|s| s.0.size()).transpose()?;
        let native = match (&frames, &item) {
            (Some(f), _) => SizeInt32 { Width: f.size.0 as i32, Height: f.size.1 as i32 },
            (_, Some(i)) => {
                let closed = on_error.clone();
                i.Closed(&TypedEventHandler::new(move |_, _| {
                    closed("What was captured was closed, turned off or unplugged.".into());
                    Ok(())
                }))?;
                duplicated.map_or_else(|| i.Size(), |(w, h)| Ok(SizeInt32 { Width: w as i32, Height: h as i32 }))?
            }
            _ => unreachable!(),
        };
        // Most H.264 encoders stop at 4096 pixels.
        let limit = if o.codec == Codec::H264 { 4096.0 } else { 8192.0 };
        let (w, h) = (native.Width as f64, native.Height as f64);
        let scale = 1f64.min(o.max_height as f64 / h).min(limit / w.max(h));
        let even = |v: f64| ((v * scale).round() as u32 & !1).max(2);
        let config = VideoConfig::new(o.codec, even(w), even(h), o.fps);
        let bitrate = if o.bitrate > 0 { o.bitrate * 1_000_000 } else { bitrate(config.width, config.height, o.fps, o.codec, o.quality) };
        let converter = Converter::new(&gpu, config.width, config.height, o.fps)?;
        let encoder = Encoder::new(gpu.clone(), config.clone(), bitrate, o.effort, key, on_frame)?;
        let info = format!(
            "{} x {}, {} fps, {}, {} Mbps, {}{}{why}",
            config.width,
            config.height,
            o.fps,
            o.codec.name(),
            bitrate / 1_000_000,
            encoder.name,
            if encoder.hardware { "" } else { " (software)" }
        );
        let interval = SECOND / o.fps as i64;
        let work = Arc::new(Mutex::new(Work {
            converter: Shared(converter),
            encoder: Some(encoder),
            size: native,
            next: i64::MIN,
            failed: false,
        }));
        let counts = Arc::new(Counts::default());
        let measure = o.measure;
        let (w, c, device) = (work.clone(), counts.clone(), Shared(gpu.winrt.clone()));
        if let Some(mut frames) = frames.take() {
            let (stop, fps) = (Arc::new(AtomicBool::new(false)), o.fps);
            let stopping = stop.clone();
            let thread = std::thread::spawn(move || {
                let mut next = Instant::now();
                while !stopping.load(Relaxed) {
                    let mut take = || -> Result<()> {
                        let texture = frames.next(fps)?.clone();
                        let mut work = w.lock().unwrap();
                        if work.encoder.is_some() { work.offer(&texture, frames.size, now(), &c, measure) } else { Ok(()) }
                    };
                    if let Err(e) = take() {
                        return on_error(format!("{e:#}"));
                    }
                    next += Duration::from_secs(1) / fps;
                    match next.checked_duration_since(Instant::now()) {
                        Some(wait) => std::thread::sleep(wait),
                        // It fell behind. Catching up would only give pictures at the same moment.
                        None => next = Instant::now(),
                    }
                }
            });
            return Ok(Self { source: Some(From::Thread(stop, Some(thread))), work, counts, info: format!("{info}, game capture"), config });
        }
        let item = item.context("There's nothing to capture")?;
        if let Some((mut screen, _)) = screen.take() {
            // While the chosen app isn't in front, other windows are on its screen.
            let app = if let Target::Window(w) = o.target.0 { Some(system::process_of(w.0 as isize)) } else { None };
            let stop = Arc::new(AtomicBool::new(false));
            let stopping = stop.clone();
            let item = Shared(item);
            let thread = std::thread::spawn(move || {
                // It says when the screen is unplugged.
                let _item = item;
                let _ = unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_ABOVE_NORMAL) };
                while !stopping.load(Relaxed) {
                    let mut take = || -> Result<()> {
                        let Some(pts) = screen.next()? else { return Ok(()) };
                        c.arrived.fetch_add(1, Relaxed);
                        let mut work = w.lock().unwrap();
                        if work.encoder.is_none() || app.is_some_and(|a| !system::in_front(a)) || !work.due(pts, interval) {
                            return Ok(());
                        }
                        let picture = screen.picture()?;
                        work.offer(picture, size_of(picture), pts, &c, measure)
                    };
                    let taken = take();
                    screen.release();
                    if let Err(e) = taken {
                        return on_error(format!("{e:#}"));
                    }
                }
            });
            return Ok(Self { source: Some(From::Thread(stop, Some(thread))), work, counts, info, config });
        }
        let source = Source::start(&gpu, &item, o.fps, o.pointer, move |pool| {
            let mut work = w.lock().unwrap();
            if work.failed || work.encoder.is_none() {
                return;
            }
            if let Err(e) = work.take(pool, &device, interval, &c, measure) {
                work.failed = true;
                drop(work);
                on_error(format!("{e:#}"));
            }
        })?;
        Ok(Self { source: Some(From::Windows { _source: source, _item: item }), work, counts, info, config })
    }

    pub fn dropped(&self) -> u64 {
        self.work.lock().unwrap().encoder.as_ref().map_or(0, |e| e.dropped())
    }

    pub fn stop(mut self) {
        self.source = None;
        // Finishing takes a while, so not with the lock held.
        let encoder = self.work.lock().unwrap().encoder.take();
        drop(encoder);
    }
}

impl Work {
    /// Gives a picture to the encoder, or leaves it out when that's still busy.
    fn offer(&mut self, texture: &ID3D11Texture2D, content: (u32, u32), pts: i64, counts: &Counts, measure: bool) -> Result<()> {
        let started = Instant::now();
        let Some(sample) = self.converter.0.convert(texture, content)? else {
            counts.no_buffer.fetch_add(1, Relaxed);
            return Ok(());
        };
        counts.kept.fetch_add(1, Relaxed);
        let convert = started.elapsed();
        let submitted = now();
        self.encoder.as_ref().unwrap().encode(sample, pts)?;
        if measure {
            let submit = started.elapsed() - convert;
            counts.timings.lock().unwrap().push(Timing { pts, convert, submit, submitted });
        }
        Ok(())
    }

    /// Whether it's time for the next picture.
    fn due(&mut self, pts: i64, interval: i64) -> bool {
        // An eighth of a frame early still counts, as screens don't refresh at exactly their rate.
        let due = pts >= self.next.saturating_sub(interval / 8);
        if due {
            self.next = if self.next == i64::MIN || pts - self.next > interval { pts + interval } else { self.next + interval };
        }
        due
    }

    fn take(
        &mut self,
        pool: &Direct3D11CaptureFramePool,
        device: &windows::Graphics::DirectX::Direct3D11::IDirect3DDevice,
        interval: i64,
        counts: &Counts,
        measure: bool,
    ) -> Result<()> {
        let Ok(frame) = pool.TryGetNextFrame() else { return Ok(()) };
        counts.arrived.fetch_add(1, Relaxed);
        let pts = frame.SystemRelativeTime()?.Duration;
        let content = frame.ContentSize()?;
        if self.due(pts, interval) {
            let texture = texture(&frame)?;
            self.offer(&texture, (content.Width.max(1) as u32, content.Height.max(1) as u32), pts, counts, measure)?;
        }
        frame.Close()?;
        if content != self.size && content.Width > 0 && content.Height > 0 {
            self.size = content;
            pool.Recreate(device, DirectXPixelFormat::B8G8R8A8UIntNormalized, 3, content)?;
        }
        Ok(())
    }
}

/// The screen as BGRA pixels, with its width and height.
pub fn screenshot(monitor: HMONITOR) -> Result<(Vec<u8>, u32, u32)> {
    // Windows never gives back one picture's worth of graphics memory for each capture session, so that's the second choice.
    if let Some(newest) = duplication::newest(monitor) {
        return newest;
    }
    duplicate(monitor).or_else(|why| capture_one(monitor).with_context(|| format!("copying the screen didn't work either: {why:#}")))
}

/// Copies what the graphics card shows. Can't do rotated screens, or ones on another graphics card.
pub fn duplicate(monitor: HMONITOR) -> Result<(Vec<u8>, u32, u32)> {
    let gpu = Gpu::new()?;
    unsafe {
        let copy = output_of(&gpu, monitor)?.DuplicateOutput(&gpu.device)?;
        let started = Instant::now();
        while started.elapsed() < Duration::from_millis(500) {
            let (mut info, mut frame) = Default::default();
            match copy.AcquireNextFrame(100, &mut info, &mut frame) {
                Err(e) if e.code() == DXGI_ERROR_WAIT_TIMEOUT => continue,
                r => r?,
            }
            let texture: ID3D11Texture2D = frame.context("Windows gave no picture")?.cast()?;
            let mut d = D3D11_TEXTURE2D_DESC::default();
            texture.GetDesc(&mut d);
            ensure!(d.Format == DXGI_FORMAT_B8G8R8A8_UNORM, "the screen has another colour format");
            let pixels = gpu.read(&texture, 0, &gpu.texture(d.Width, d.Height, d.Format, true)?)?;
            copy.ReleaseFrame()?;
            // The first frame can come before it has a picture.
            if pixels.as_chunks::<4>().0.iter().any(|p| p[..3] != [0; 3]) {
                return Ok((pixels, d.Width, d.Height));
            }
        }
    }
    bail!("the picture stayed black")
}

fn capture_one(monitor: HMONITOR) -> Result<(Vec<u8>, u32, u32)> {
    let gpu = Gpu::new()?;
    let (send, receive) = mpsc::channel();
    let source = Source::start(&gpu, &item_for(Target::Screen(monitor))?, 60, false, move |pool| {
        if let Ok(frame) = pool.TryGetNextFrame() {
            let _ = send.send(Shared(frame));
        }
    })?;
    let frame = receive.recv_timeout(Duration::from_secs(3)).context("Windows didn't send a picture of the screen")?;
    let texture = texture(&frame)?;
    let (w, h) = size_of(&texture);
    let pixels = gpu.read(&texture, 0, &gpu.texture(w, h, DXGI_FORMAT_B8G8R8A8_UNORM, true)?)?;
    drop(source);
    Ok((pixels, w, h))
}
