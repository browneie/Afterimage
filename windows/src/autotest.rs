use crate::{
    audio::{Kind, LEFT_OUT, listen, play_note, present},
    capture::{Capture, Options, Target, Timing, duplicate, item_for},
    encoder::{Encoder, decoder_names, hardware_names, start_media_foundation},
    convert::export,
    engine::{Command, Engine, Event},
    gpu::{Converter, Gpu},
    logic::{Export, Format, uhd_size},
    phone::{Server, Work, fetch, new_key},
    media::{Codec, Quality, RATE, SECOND, VideoConfig, bitrate},
    mp4::Clip,
    player::Player,
    replay::peak_db,
    report::{Report, find_tone, per_minute, spread},
    settings::{Effort, Settings},
    stats::{Meter, find},
    system::*,
};
use anyhow::{Context, Result, anyhow, bail, ensure};
use std::{
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex, OnceLock,
        atomic::{AtomicBool, AtomicU8, Ordering::Relaxed},
        mpsc::{Receiver, channel},
    },
    thread::{JoinHandle, sleep},
    time::{Duration, Instant},
};
use windows::{
    Graphics::{Capture::{Direct3D11CaptureFramePool, GraphicsCaptureItem}, DirectX::DirectXPixelFormat, SizeInt32},
    Win32::{
        Foundation::{COLORREF, HWND, LPARAM, LRESULT, RECT, WPARAM},
        Graphics::{Dwm::DwmFlush, Dxgi::*, Gdi::*},
        Media::MediaFoundation::*,
        System::{
            Com::{COINIT_MULTITHREADED, CoInitializeEx},
            Power::{GetSystemPowerStatus, SYSTEM_POWER_STATUS},
        },
        UI::{
            HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI},
            WindowsAndMessaging::*,
        },
    },
    core::{BOOL, HSTRING, Interface, w},
};

/// Why a step can't run on this PC. That isn't a failure.
#[derive(Debug)]
struct Skip(String);

impl std::fmt::Display for Skip {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}
impl std::error::Error for Skip {}

fn seconds(s: u64) -> Duration {
    Duration::from_secs(s)
}

fn ms(d: Duration) -> f64 {
    d.as_secs_f64() * 1000.0
}

/// Runs one step on a thread of its own, so that one that fails or hangs doesn't stop the rest.
fn step<T: Send + 'static>(
    report: &Report,
    name: &str,
    limit: u64,
    work: impl FnOnce(&Report) -> Result<(String, T)> + Send + 'static,
) -> Option<T> {
    report.doing(name);
    let (send, done) = channel();
    let inner = report.clone();
    let thread = std::thread::spawn(move || {
        // Fails only when the thread was set up already, and then it's usable as it is.
        let _ = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        let _ = send.send(work(&inner));
    });
    match done.recv_timeout(seconds(limit)) {
        Ok(Ok((detail, value))) => {
            report.pass(name, &detail);
            return Some(value);
        }
        Ok(Err(e)) => match e.downcast_ref::<Skip>() {
            Some(why) => report.skip(name, &why.0),
            None => report.fail(name, &format!("{e:#}")),
        },
        Err(_) if thread.is_finished() => report.fail(name, "it crashed"),
        Err(_) => report.fail(name, &format!("still not done after {limit} seconds, so it's left behind")),
    }
    None
}

const MOVING: u8 = 0;
const BLACK: u8 = 1;
const WHITE: u8 = 2;
const CLOSED: u8 = 3;

/// A window with a moving picture. Windows only hands over frames when something on the screen changes.
struct Motion {
    show: Arc<AtomicU8>,
    thread: Option<JoinHandle<()>>,
}

unsafe extern "system" fn window_message(window: HWND, message: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    unsafe { DefWindowProcW(window, message, w, l) }
}

impl Motion {
    fn start(screen: HMONITOR) -> Self {
        let show = Arc::new(AtomicU8::new(MOVING));
        let (shown, screen) = (show.clone(), Shared(screen));
        let thread = std::thread::spawn(move || {
            let screen = screen;
            let _ = unsafe { Self::draw(screen.0, &shown) };
        });
        Self { show, thread: Some(thread) }
    }

    unsafe fn draw(screen: HMONITOR, show: &AtomicU8) -> Result<()> {
        unsafe {
            let (x, y, sw, sh) = monitor_area(screen);
            let (w, h) = ((sw * 2 / 3).clamp(320, 1600), (sh * 2 / 3).clamp(240, 900));
            let class = w!("AfterimageTest");
            RegisterClassW(&WNDCLASSW { lpfnWndProc: Some(window_message), lpszClassName: class, ..Default::default() });
            let window = CreateWindowExW(
                WS_EX_TOPMOST | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW,
                class,
                w!("Test"),
                WS_POPUP | WS_VISIBLE,
                x + (sw - w) / 2,
                y + (sh - h) / 2,
                w,
                h,
                None,
                None,
                None,
                None,
            )?;
            let to = GetDC(Some(window));
            // Twice as wide as the window, with fine detail like a game's, so the encoder has real work.
            let from = CreateCompatibleDC(Some(to));
            let picture = CreateCompatibleBitmap(to, w * 2, h);
            SelectObject(from, picture.into());
            let mut noise = 1u32;
            let pixels: Vec<u32> = (0..h as u32)
                .flat_map(|y| (0..w as u32 * 2).map(move |x| (x % w as u32, y)))
                .map(|(x, y)| {
                    noise = noise.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                    let block = if (x / 40 + y / 40) % 2 == 0 { 90 } else { 30 };
                    let c = |v: u32| (v + (noise >> 28)).min(255);
                    c(block + x / 16) << 16 | c(block + y / 8) << 8 | c(150 - block)
                })
                .collect();
            let info = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: w * 2,
                    biHeight: -h,
                    biPlanes: 1,
                    biBitCount: 32,
                    ..Default::default()
                },
                ..Default::default()
            };
            SetDIBitsToDevice(from, 0, 0, w as u32 * 2, h as u32, 0, 0, 0, h as u32, pixels.as_ptr() as _, &info, DIB_RGB_COLORS);
            drop(pixels);
            let whole = RECT { left: 0, top: 0, right: w, bottom: h };
            let (mut at, mut last, mut message) = (0, MOVING, MSG::default());
            loop {
                while PeekMessageW(&mut message, None, 0, 0, PM_REMOVE).as_bool() {
                    DispatchMessageW(&message);
                }
                let now = show.load(Relaxed);
                match now {
                    CLOSED => break,
                    MOVING => {
                        at = (at + 6) % w;
                        let _ = BitBlt(to, 0, 0, w, h, Some(from), at, 0, SRCCOPY);
                    }
                    _ if now != last => {
                        let brush = CreateSolidBrush(COLORREF(if now == WHITE { 0xFFFFFF } else { 0 }));
                        FillRect(to, &whole, brush);
                        let _ = DeleteObject(brush.into());
                    }
                    _ => {}
                }
                last = now;
                // Waits for the next refresh of the screen.
                if DwmFlush().is_err() {
                    sleep(Duration::from_millis(8));
                }
            }
            let _ = DeleteDC(from);
            let _ = DeleteObject(picture.into());
            ReleaseDC(Some(window), to);
            let _ = DestroyWindow(window);
        }
        Ok(())
    }
}

impl Drop for Motion {
    fn drop(&mut self) {
        self.show.store(CLOSED, Relaxed);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

/// What this process uses over some seconds. `settle` of them don't count for the growth.
fn measure(report: &Report, what: &str, length: u64, settle: u64) -> Result<f64> {
    let mut meter = Meter::new(std::process::id())?;
    let (before, start) = (meter.private_mb(), Instant::now());
    let mut memory = Vec::new();
    for _ in 0..length {
        sleep(seconds(1));
        meter.sample();
        memory.push((start.elapsed().as_secs_f64(), meter.private_mb()));
    }
    let growth = per_minute(&memory[(settle as usize).min(memory.len())..]);
    let (threads, handles) = meter.counts();
    report.note(
        &format!("{what}, use"),
        &format!("{}; RAM {before:.0} MB at the start, growing {growth:.1} MB a minute; {threads} threads, {handles} handles", meter.usage()),
    );
    Ok(growth)
}

fn pc(report: &Report) -> Result<(String, ())> {
    report.note("Program", concat!("Rust test ", env!("CARGO_PKG_VERSION")));
    report.note("Windows", &windows_version());
    let cores = std::thread::available_parallelism().map_or(0, |n| n.get());
    report.note("Processor", &format!("{}, {cores} threads", processor_name()));
    report.note("RAM", &format!("{:.1} GB", memory_gb()));
    unsafe {
        let mut power = SYSTEM_POWER_STATUS::default();
        let _ = GetSystemPowerStatus(&mut power);
        let source = match power.ACLineStatus {
            0 => format!("battery, {}%", power.BatteryLifePercent),
            1 => "plugged in".into(),
            _ => "Windows doesn't say".into(),
        };
        report.note("Power", &format!("{source}{}", if power.SystemStatusFlag == 1 { ", battery saver is on" } else { "" }));
        let factory: IDXGIFactory1 = CreateDXGIFactory1()?;
        for i in 0.. {
            let Ok(card) = factory.EnumAdapters1(i) else { break };
            let d = card.GetDesc1()?;
            let v = card.CheckInterfaceSupport(&IDXGIDevice::IID).unwrap_or(0) as u64;
            let name = String::from_utf16_lossy(&d.Description);
            report.note(
                &format!("Graphics card {}", i + 1),
                &format!(
                    "{}, driver {}.{}.{}.{}, {:.1} GB of its own, {:.1} GB shared{}",
                    name.trim_end_matches('\0'),
                    v >> 48,
                    v >> 32 & 0xFFFF,
                    v >> 16 & 0xFFFF,
                    v & 0xFFFF,
                    d.DedicatedVideoMemory as f64 / 1e9,
                    d.SharedSystemMemory as f64 / 1e9,
                    if d.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32 != 0 { ", software" } else { "" }
                ),
            );
        }
        report.note("Graphics card that's used", &Gpu::new()?.name);
        let mut screens: Vec<HMONITOR> = Vec::new();
        let _ = EnumDisplayMonitors(None, None, Some(add_screen), LPARAM(&raw mut screens as isize));
        for (i, screen) in screens.iter().enumerate() {
            let (_, _, w, h) = monitor_area(*screen);
            let (mut dpi, mut same) = (96, 96);
            let _ = GetDpiForMonitor(*screen, MDT_EFFECTIVE_DPI, &mut dpi, &mut same);
            let main = if *screen == main_monitor() { ", the main one" } else { "" };
            let tested = if *screen == active_monitor() { ", tested" } else { "" };
            report.note(
                &format!("Screen {}", i + 1),
                &format!("{w} x {h}, {} Hz, scale {}%{main}{tested}", refresh_rate(*screen), dpi * 100 / 96),
            );
        }
    }
    report.note("Drive with the clips", &match free_space(&clips_folder()?) {
        Some(b) => format!("{:.0} GB free", b as f64 / 1e9),
        None => "Windows doesn't say how much is free".into(),
    });
    let names = |l: Vec<String>| if l.is_empty() { "none".into() } else { l.join(", ") };
    for codec in [Codec::H264, Codec::Hevc, Codec::Av1] {
        report.note(&format!("{} encoders in the graphics card", codec.name()), &names(hardware_names(codec)));
        report.note(&format!("{} decoders", codec.name()), &names(decoder_names(codec)));
    }
    report.note("HEVC clips", if decoder_names(Codec::Hevc).is_empty() { "can't be played here" } else { "can be played here" });
    report.note("Sound", &format!("output: {}, microphone: {}", present(Kind::System), present(Kind::Microphone)));
    Ok((String::new(), ()))
}

unsafe extern "system" fn add_screen(screen: HMONITOR, _: HDC, _: *mut RECT, list: LPARAM) -> BOOL {
    unsafe { (*(list.0 as *mut Vec<HMONITOR>)).push(screen) };
    true.into()
}

/// The shipping app, when it's running. It's only looked at.
fn shipping() -> Vec<(&'static str, Meter)> {
    let own = std::process::id();
    let all = ["Afterimage.exe", "Rewind.exe"].into_iter().flat_map(|n| find(n).into_iter().map(move |pid| (n, pid)));
    all.filter(|p| p.1 != own).filter_map(|(n, pid)| Some((n, Meter::new(pid).ok()?))).collect()
}

/// Measures the shipping app on the side. The number says how many seconds.
fn compare(report: &Report, when: &str, length: u64) -> JoinHandle<()> {
    let (report, when) = (report.clone(), when.to_string());
    std::thread::spawn(move || {
        let mut apps = shipping();
        for _ in 0..length {
            sleep(seconds(1));
            apps.iter_mut().for_each(|a| a.1.sample());
        }
        for (name, m) in &apps {
            let (threads, handles) = m.counts();
            report.note(&format!("{name}, {when}"), &format!("{}; {threads} threads, {handles} handles", m.usage()));
        }
        if apps.is_empty() {
            report.note("The shipping app", "isn't running, so there's nothing to compare with");
        }
    })
}

fn between(pts: impl Iterator<Item = i64>) -> Vec<f64> {
    let mut pts: Vec<i64> = pts.collect();
    pts.sort_unstable();
    pts.windows(2).map(|p| (p[1] - p[0]) as f64 / 10_000.0).collect()
}

/// Captures for some seconds without saving anything, and measures every part.
fn mode(report: &Report, codec: Codec, fps: u32, length: u64) -> Result<(String, ())> {
    if codec != Codec::H264 && hardware_names(codec).is_empty() {
        bail!(Skip(format!("this graphics card can't record {}", codec.name())));
    }
    let name = format!("{} at {fps} fps", codec.name());
    let out: Arc<Mutex<Vec<(i64, i64, usize)>>> = Arc::default();
    let trouble: Arc<Mutex<Option<String>>> = Arc::default();
    let (sink, wrong) = (out.clone(), trouble.clone());
    let began = now();
    let o = Options { target: Shared(Target::Screen(active_monitor())), game: None, fps, codec, max_height: u32::MAX, quality: Quality::High, bitrate: 0, effort: Effort::Best, pointer: true, measure: true };
    let capture = Capture::start(
        &o,
        Arc::default(),
        move |f| sink.lock().unwrap().push((f.pts, now(), f.data.len())),
        move |e| *wrong.lock().unwrap() = Some(e),
    )?;
    let started = now();
    report.note(&name, &capture.info);
    measure(report, &name, length, 2)?;
    let dropped = capture.dropped();
    let (counts, config) = (capture.counts.clone(), capture.config.clone());
    let stopping = Instant::now();
    capture.stop();
    let stopping = ms(stopping.elapsed());
    if let Some(e) = trouble.lock().unwrap().take() {
        bail!(e);
    }
    let out = out.lock().unwrap();
    let (Some(first), Some(last)) = (out.first(), out.last()) else { bail!("The encoder gave no frames") };
    let timings = counts.timings.lock().unwrap();
    report.note(
        &format!("{name}, start and stop"),
        &format!("{:.0} ms to start, {:.0} ms to the first frame, {stopping:.0} ms to stop", (started - began) as f64 / 1e4, (first.1 - began) as f64 / 1e4),
    );
    report.note(
        &format!("{name}, frames"),
        &format!(
            "{} arrived, {} kept, {} encoded, {dropped} dropped by the encoder, {} without a free buffer",
            counts.arrived.load(Relaxed),
            counts.kept.load(Relaxed),
            out.len(),
            counts.no_buffer.load(Relaxed)
        ),
    );
    let each = |f: fn(&Timing) -> f64| spread(&timings.iter().map(f).collect::<Vec<_>>());
    report.note(&format!("{name}, between frames"), &spread(&between(timings.iter().map(|t| t.pts))));
    report.note(&format!("{name}, converting"), &each(|t| ms(t.convert)));
    report.note(&format!("{name}, handing over"), &each(|t| ms(t.submit)));
    let given: std::collections::HashMap<i64, i64> = timings.iter().map(|t| (t.pts, t.submitted)).collect();
    let delays: Vec<f64> = out.iter().filter_map(|f| Some((f.1 - given.get(&f.0)?) as f64 / 1e4)).collect();
    report.note(&format!("{name}, encoder delay"), &spread(&delays));
    let length = (last.0 - first.0).max(1) as f64 / SECOND as f64;
    let real = out.iter().map(|f| f.2).sum::<usize>() as f64 * 8.0 / length / 1e6;
    let wanted = bitrate(config.width, config.height, fps, codec, Quality::High) as f64 / 1e6;
    report.note(&format!("{name}, bitrate"), &format!("{wanted:.1} Mbps wanted, {real:.1} Mbps real"));
    let rate = (out.len() - 1) as f64 / length;
    let possible = fps.min(refresh_rate(active_monitor()).max(1)) as f64;
    ensure!(rate >= possible * 0.9, "only {rate:.1} fps of {possible:.0}");
    Ok((format!("{rate:.1} fps"), ()))
}

/// The engine with its events, the way the interface uses it.
struct Recorder {
    engine: Engine,
    events: Receiver<Event>,
}

impl Recorder {
    fn start(settings: Settings, folder: &Path) -> Self {
        let (send, events) = channel();
        let send = Mutex::new(send);
        let engine = Engine::start(settings, folder.into(), move |e| {
            let _ = send.lock().unwrap().send(e);
        });
        Self { engine, events }
    }

    /// The next file it says is ready. Any error is a failure.
    fn file(&self, limit: u64) -> Result<(PathBuf, f64)> {
        match self.events.recv_timeout(seconds(limit)) {
            Ok(Event::Saved(p, s) | Event::Recorded(p, s) | Event::Session(p, s, _)) => Ok((p, s)),
            Ok(Event::Bookmarked(_)) => bail!("it bookmarked instead"),
            Ok(Event::Screenshot(p)) => Ok((p, 0.0)),
            Ok(Event::Error(e)) => bail!(e),
            Err(_) => bail!("no answer after {limit} seconds"),
        }
    }

    fn no_errors(&self) -> Result<()> {
        for e in self.events.try_iter() {
            if let Event::Error(e) = e {
                bail!(e);
            }
        }
        Ok(())
    }

    fn until(&self, what: &str, limit: u64, done: impl Fn(&Engine) -> bool) -> Result<Duration> {
        let start = Instant::now();
        while !done(&self.engine) {
            ensure!(start.elapsed() < seconds(limit), "{what} took longer than {limit} seconds");
            sleep(Duration::from_millis(5));
        }
        Ok(start.elapsed())
    }
}

impl Drop for Recorder {
    fn drop(&mut self) {
        self.engine.quit();
    }
}

fn settings(microphone: bool) -> Settings {
    Settings { replay_seconds: 15, system_sound: present(Kind::System), microphone, ..Default::default() }
}

/// Opens a finished file again and checks everything in it.
fn check(report: &Report, name: &str, path: &Path, expected: f64, slack: f64, tracks: usize) -> Result<()> {
    let clip = Clip::open(path)?;
    let (length, times, sounds) = (clip.seconds(), clip.times(), clip.sounds());
    let size = std::fs::metadata(path)?.len() as f64;
    let c = clip.config();
    let tracks_text: Vec<_> = sounds.iter().map(|s| format!("{} {:.2} s", s.0, s.1)).collect();
    report.note(
        &format!("{name}, file"),
        &format!(
            "{} {} x {}, {length:.2} s, {} frames, sound: {}, {:.1} MB, {:.1} Mbps",
            c.codec.name(),
            c.width,
            c.height,
            clip.frames(),
            if sounds.is_empty() { "none".into() } else { tracks_text.join(" and ") },
            size / 1e6,
            size * 8.0 / length.max(0.001) / 1e6
        ),
    );
    let gaps: Vec<f64> = times.windows(2).map(|t| (t[1] - t[0]) * 1000.0).collect();
    report.note(&format!("{name}, between frames in the file"), &spread(&gaps));
    ensure!((length - expected).abs() <= slack, "{name} is {length:.2} s long instead of {expected:.2} s");
    ensure!(gaps.iter().all(|g| *g > 0.0), "{name} has frames out of order");
    ensure!(sounds.len() == tracks, "{name} has {} sound tracks instead of {tracks}", sounds.len());
    for (sound, s) in &sounds {
        ensure!((s - length).abs() < 1.5, "{name}: the {sound} sound is {s:.2} s long, the picture {length:.2} s");
    }
    ensure!(!crate::mp4::part(path).exists(), "{name} left a temporary file behind");
    Ok(())
}

/// Instant Replay with a recording, a clip and a screenshot at the same time.
fn together(report: &Report, folder: &Path) -> Result<(String, PathBuf)> {
    let s = settings(present(Kind::Microphone));
    let tracks = s.system_sound as usize + s.microphone as usize;
    let r = Recorder::start(s, folder);
    let first = r.until("Instant Replay", 10, |e| e.status().buffered > 0.0)?;
    report.note("Instant Replay, first footage after", &format!("{:.0} ms", ms(first)));
    sleep(seconds(3));
    r.engine.send(Command::Record);
    let began = r.until("The recording", 5, |e| e.status().recording.is_some_and(|s| s > 0.0))?;
    report.note("Recording, began after", &format!("{:.0} ms", ms(began)));
    measure(report, "Instant Replay and recording", 9, 2)?;
    let bytes = r.engine.replay_bytes() as f64 / 1e6;
    report.note("Instant Replay, footage in RAM", &format!("{bytes:.1} MB for {:.1} s", r.engine.status().buffered));
    r.engine.send(Command::Screenshot);
    let start = Instant::now();
    let (picture, _) = r.file(10).context("Screenshot")?;
    let (w, h) = image::image_dimensions(&picture)?;
    report.note("Screenshot", &format!("{w} x {h}, {:.0} ms, {:.1} MB", ms(start.elapsed()), std::fs::metadata(&picture)?.len() as f64 / 1e6));
    let area = monitor_area(active_monitor());
    ensure!((w as i32, h as i32) == (area.2, area.3), "the screenshot isn't the size of the screen");
    let buffered = r.engine.status().buffered;
    r.engine.send(Command::Save);
    let start = Instant::now();
    let (clip, length) = r.file(20).context("Saving a clip")?;
    let (took, size) = (start.elapsed().as_secs_f64(), std::fs::metadata(&clip)?.len() as f64 / 1e6);
    report.note("Clip, saving", &format!("{size:.1} MB in {:.0} ms, {:.0} MB a second", took * 1000.0, size / took));
    ensure!((length - buffered).abs() < 1.0, "the clip is {length:.2} s long, but {buffered:.2} s was kept");
    let recorded = r.engine.status().recording.context("The recording stopped by itself")?;
    r.engine.send(Command::Record);
    let start = Instant::now();
    let (recording, length) = r.file(20).context("Finishing the recording")?;
    report.note("Recording, finishing", &format!("{:.0} ms", ms(start.elapsed())));
    ensure!((length - recorded).abs() < 1.0, "the recording is {length:.2} s long, but {recorded:.2} s was shown");
    ensure!(r.engine.status().replay_on && r.engine.status().buffered > 5.0, "Instant Replay lost its footage when the recording ended");
    r.no_errors()?;
    check(report, "Clip", &clip, buffered, 1.0, tracks)?;
    check(report, "Recording", &recording, recorded, 1.0, tracks)?;
    Ok((String::new(), clip))
}

fn trimming(report: &Report, clip: &Path, folder: &Path) -> Result<(String, ())> {
    let path = folder.join("Trimmed.mp4");
    let mut c = Clip::open(clip)?;
    let (sounds, start) = (c.sounds().len(), Instant::now());
    let length = c.trim(3.0, 7.0, &path)?;
    let took = ms(start.elapsed());
    // It starts at a keyframe, and there's one every two seconds.
    ensure!((3.9..6.2).contains(&length), "it's {length:.2} s long instead of 4 to 6 s");
    check(report, "Trimmed clip", &path, length, 0.1, sounds)?;
    Ok((format!("{took:.0} ms"), ()))
}

/// Keeps everything on the drive, bookmarks a moment of it and changes the settings halfway, which makes a second file.
fn whole_session(report: &Report, folder: &Path) -> Result<(String, ())> {
    if free_space(folder).is_some_and(|f| f < 11_000_000_000) {
        bail!(Skip("a session needs more than 10 GB of free space".into()));
    }
    let wanted = Settings { sessions: true, replay_seconds: 3, max_height: 720, ..settings(false) };
    let r = Recorder::start(wanted.clone(), folder);
    r.until("the session", 10, |e| e.status().buffered > 2.0)?;
    sleep(seconds(3));
    r.engine.send(Command::Save);
    let Ok(Event::Bookmarked(length)) = r.events.recv_timeout(seconds(5)) else { bail!("saving a replay didn't bookmark") };
    ensure!((length - 3.0).abs() < 0.2, "the bookmark is {length:.1} s long instead of 3");
    ensure!(r.engine.replay_bytes() == 0, "the session is in memory too");
    sleep(seconds(1));
    r.engine.send(Command::Change(Settings { max_height: 480, ..wanted }));
    let next = || match r.events.recv_timeout(seconds(15)) {
        Ok(Event::Session(path, seconds, marks)) => Ok((path, seconds, marks)),
        Ok(Event::Error(e)) => bail!(e),
        _ => bail!("no session was saved"),
    };
    let (first, long, marks) = next()?;
    ensure!(marks == 1 && long > 4.0, "the first part has {marks} bookmarks and is {long:.1} s long");
    let noted = crate::clips::note(&first, crate::clips::MARKS).map(|t| crate::logic::parse_marks(&t)).unwrap_or_default();
    ensure!(noted.len() == 1 && noted[0].1 as f64 <= long * 1000.0 + 1.0, "the bookmark in the file is {noted:?}");
    check(report, "Session", &first, long, 0.3, Clip::open(&first)?.sounds().len())?;
    sleep(seconds(3));
    r.engine.send(Command::Replay(false));
    let (second, rest, marks) = next()?;
    ensure!(marks == 0 && second != first && Clip::open(&second)?.config().height <= 480, "the second part is wrong");
    Ok((format!("{long:.1} s with a bookmark, then {rest:.1} s in the new size"), ()))
}

/// Saves two seconds as every format, and stops one halfway.
fn converting(report: &Report, clip: &Path, folder: &Path) -> Result<(String, ())> {
    let c = Clip::open(clip)?;
    let (sounds, own) = (c.sounds().len(), c.config());
    let bits = |path: &Path| -> Result<f64> { Ok(std::fs::metadata(path)?.len() as f64 * 8.0 / Clip::open(path)?.seconds()) };
    let mut wrong = Vec::new();
    let mut made = 0;
    let trials = [(Format::H264, 25), (Format::H264, 85), (Format::Hevc, 65), (Format::Uhd, 65)];
    for (format, quality) in trials {
        let name = format!("{} at {quality}", format.name());
        let path = folder.join(format!("{name}.mp4"));
        let (start, how) = (Instant::now(), Export { format, quality, sounds: vec![100; sounds], blur: None, keys: None });
        let mut try_it = || -> Result<()> {
            let length = export(clip, 3.0, 5.0, &how, &path, |_| {}, &AtomicBool::new(false))?;
            let took = start.elapsed().as_secs_f64();
            let new = Clip::open(&path)?;
            let size = (new.config().width, new.config().height);
            report.note(&format!("Converting to {name}"), &format!("{} x {}, {length:.2} s in {took:.1} s, {:.1} Mbps (was {:.1})", size.0, size.1, bits(&path)? / 1e6, bits(clip)? / 1e6));
            let wanted = if format == Format::Uhd { uhd_size(own.width, own.height).context("the screen is 4K")? } else { (own.width, own.height) };
            ensure!(size == wanted, "it has another size");
            ensure!((length - 2.0).abs() < 0.1, "it's {length:.2} s long instead of 2 s");
            check(report, &format!("Converted to {name}"), &path, length, 0.1, sounds)?;
            made += 1;
            Ok(())
        };
        if let Err(e) = try_it() {
            wrong.push(format!("{name}: {e:#}"));
        }
    }
    let silent = folder.join("Silent.mp4");
    export(clip, 3.0, 5.0, &Export { format: Format::Original, quality: 100, sounds: vec![0; sounds], blur: None, keys: None }, &silent, |_| {}, &AtomicBool::new(false))?;
    ensure!(Clip::open(&silent)?.sounds().is_empty(), "sound was kept that wasn't picked");
    if sounds > 0 {
        let quiet = folder.join("Quieter.mp4");
        let half = Export { format: Format::Original, quality: 100, sounds: vec![50; sounds], blur: None, keys: None };
        let length = export(clip, 3.0, 5.0, &half, &quiet, |_| {}, &AtomicBool::new(false))?;
        check(report, "At half the volume", &quiet, length, 0.1, sounds)?;
        let whole = folder.join("Same volume.mp4");
        Clip::open(clip)?.trim(3.0, 5.0, &whole)?;
        let loud = |path: &Path| -> Result<f64> {
            let (mut sum, mut count) = (0.0, 0);
            decode(path, MFAudioFormat_Float, |_, data, _| {
                for s in data.as_chunks::<4>().0 {
                    sum += f64::from(f32::from_le_bytes(*s)).powi(2);
                    count += 1;
                }
            })?;
            Ok((sum / count.max(1) as f64).sqrt())
        };
        let (before, after) = (loud(&whole)?, loud(&quiet)?);
        report.note("Half the volume", &format!("{before:.5} became {after:.5}; the sound encoder's delay is {} samples", crate::convert::encoder_delay()?));
        // Too quiet to say anything about.
        ensure!(before < 0.001 || (0.4..0.6).contains(&(after / before)), "half the volume went from {before:.5} to {after:.5}");
    }
    let (stop, path) = (AtomicBool::new(false), folder.join("Stopped.mp4"));
    let how = Export { format: Format::H264, quality: 25, sounds: vec![100; sounds], blur: None, keys: None };
    let stopped = export(clip, 0.0, 5.0, &how, &path, |done| stop.store(done > 0.3, Relaxed), &stop);
    let left: Vec<_> = std::fs::read_dir(folder)?.flatten().map(|f| f.file_name().to_string_lossy().into_owned()).filter(|n| n.starts_with("Stopped")).collect();
    ensure!(stopped.is_err() && left.is_empty(), "stopping left {}", left.join(", "));
    ensure!(wrong.is_empty(), "{}", wrong.join("; "));
    Ok((format!("{made} formats, without sound, and stopping"), ()))
}

fn plain(format: Format, sounds: usize) -> Export {
    Export { format, quality: 65, sounds: vec![100; sounds], blur: None, keys: None }
}

fn gif_and_mp3(report: &Report, clip: &Path, folder: &Path) -> Result<(String, ())> {
    use image::AnimationDecoder;
    let sounds = Clip::open(clip)?.sounds().len();
    let go = AtomicBool::new(false);
    let path = folder.join("Test.gif");
    let start = Instant::now();
    let length = export(clip, 1.0, 4.0, &plain(Format::Gif, 0), &path, |_| {}, &go)?;
    report.note("Saving a GIF", &format!("{length:.1} s in {:.1} s, {:.1} MB", start.elapsed().as_secs_f64(), std::fs::metadata(&path)?.len() as f64 / 1e6));
    let frames = image::codecs::gif::GifDecoder::new(std::io::BufReader::new(std::fs::File::open(&path)?))?.into_frames().collect_frames()?;
    let lasts: u32 = frames.iter().map(|f| f.delay().numer_denom_ms()).map(|(n, d)| n / d.max(1)).sum();
    ensure!((lasts as f64 / 1000.0 - 3.0).abs() < 0.15, "the GIF lasts {lasts} ms instead of 3 s");
    // The clip's own picture, in a format that always starts at the top, to see that the GIF isn't upside down.
    let first = frames.first().context("the GIF is empty")?.buffer();
    let (w, h) = first.dimensions();
    let mut same = None;
    decode(clip, MFVideoFormat_NV12, |time, pixels, (cw, ch)| {
        if time >= SECOND && same.is_none() {
            let differ = |flip: bool| -> f64 {
                let spots = (0..w).step_by(8).flat_map(|x| (0..h).step_by(8).map(move |y| (x, y)));
                let one = |(x, y): (u32, u32)| {
                    let from = if flip { h - 1 - y } else { y };
                    let bright = pixels.get(((y * ch / h) * cw + x * cw / w) as usize).copied().unwrap_or(0) as f64;
                    let p = first.get_pixel(x, from).0.map(f64::from);
                    (bright - 16.0 - 0.183 * p[0] - 0.614 * p[1] - 0.062 * p[2]).abs()
                };
                spots.map(one).sum::<f64>()
            };
            same = Some((differ(false), differ(true)));
        }
    })?;
    let (right, flipped) = same.context("the clip has no picture there")?;
    report.note("GIF against the clip", &format!("{right:.0} as it is, {flipped:.0} upside down, {} pictures of {w} x {h}", frames.len()));
    ensure!(right <= flipped * 1.1, "the GIF is upside down");
    ensure!(export(clip, 0.0, 30.0, &plain(Format::Gif, 0), &folder.join("Long.gif"), |_| {}, &go).is_ok() || Clip::open(clip)?.seconds() > 20.0, "a short clip was too long for a GIF");
    if sounds == 0 {
        return Ok(("GIF; the clip has no sound for an MP3".into(), ()));
    }
    let path = folder.join("Test.mp3");
    let start = Instant::now();
    export(clip, 1.0, 4.0, &plain(Format::Mp3, sounds), &path, |_| {}, &go)?;
    let took = start.elapsed().as_secs_f64();
    let mut samples = 0;
    decode(&path, MFAudioFormat_Float, |_, data, _| samples += data.len() / 8)?;
    let length = samples as f64 / RATE as f64;
    report.note("Saving an MP3", &format!("{length:.2} s in {took:.1} s, {:.0} kbps", std::fs::metadata(&path)?.len() as f64 * 8.0 / 3000.0));
    ensure!((length - 3.0).abs() < 0.15, "the MP3 is {length:.2} s long instead of 3 s");
    Ok(("both play, with the right length".into(), ()))
}

/// Puts keys on a clip and looks for them in the picture.
fn keys_on_a_clip(report: &Report, clip: &Path, folder: &Path) -> Result<(String, ())> {
    use crate::inputs::{KEYS, Place, Track, W, boxes, draw};
    let source = folder.join("With keys.mp4");
    std::fs::copy(clip, &source)?;
    // W goes down after a second of the part that's saved.
    let track = Track(vec![(0, 0), (2000, W)]);
    crate::clips::set_note(&source, crate::clips::INPUTS, Some(&track.text())).context("the drive can't keep notes")?;
    let path = folder.join("Keys drawn.mp4");
    let sounds = Clip::open(clip)?.sounds().len();
    let (start, how) = (Instant::now(), Export { keys: Some(Place::BottomLeft), ..plain(Format::H264, sounds) });
    let length = export(&source, 1.0, 3.0, &how, &path, |_| {}, &AtomicBool::new(false))?;
    let made = Clip::open(&path)?;
    let config = made.config();
    let w = KEYS.iter().position(|k| k.0 == W).context("W isn't there")?;
    let (x, y, bw, bh) = boxes(Place::BottomLeft, config.width, config.height)[w];
    // In a corner of the key, away from the letter.
    let spot = (x + bw / 6, y + bh / 6);
    let (mut up, mut down) = (None, None);
    decode(&path, MFVideoFormat_NV12, |time, pixels, (width, _)| {
        let bright = pixels.get((spot.1 * width + spot.0) as usize).copied();
        if time < SECOND / 2 { up = up.or(bright) } else if time > SECOND * 3 / 2 { down = down.or(bright) }
    })?;
    let (up, down) = (up.context("no early picture")?, down.context("no late picture")?);
    report.note("Keys on a clip", &format!("{length:.2} s in {:.1} s; W is {up} bright, then {down}", start.elapsed().as_secs_f64()));
    let pixels = draw("W", bw, bh, false)?;
    ensure!(pixels.as_chunks::<4>().0.iter().any(|p| p[0] > 200), "the letters aren't drawn");
    ensure!(up < 80 && down > 180, "W should turn from dark to bright, and went from {up} to {down}");
    ensure!((made.seconds() - 2.0).abs() < 0.1, "it's {:.2} s long instead of 2 s", made.seconds());
    Ok(("W lights up when it's held".into(), ()))
}

fn blurring(report: &Report, clip: &Path, folder: &Path) -> Result<(String, ())> {
    if blur().is_none() {
        bail!(Skip("f0e blur isn't installed. To test it, install it in Settings, Add-ons, then start the test again".into()));
    }
    let sounds = Clip::open(clip)?.sounds().len();
    for (name, format) in [("same format", Format::Original), ("H.264", Format::H264)] {
        let how = Export { blur: crate::blur::Preset::usual().into_iter().next(), ..plain(format, sounds) };
        let path = folder.join(format!("Blurred {name}.mp4"));
        let start = Instant::now();
        let length = export(clip, 1.0, 3.0, &how, &path, |_| {}, &AtomicBool::new(false))?;
        report.note(&format!("Blurring, {name}"), &format!("{length:.2} s in {:.1} s", start.elapsed().as_secs_f64()));
        ensure!((length - 2.0).abs() < 0.15, "{name}: it's {length:.2} s long instead of 2 s");
        check(report, &format!("Blurred clip, {name}"), &path, length, 0.15, sounds)?;
    }
    let (stop, start) = (AtomicBool::new(false), Instant::now());
    let how = Export { blur: crate::blur::Preset::usual().into_iter().next(), ..plain(Format::H264, sounds) };
    let path = folder.join("Stopped blur.mp4");
    let stopped = export(clip, 0.0, 5.0, &how, &path, |done| stop.store(done > 0.05, Relaxed), &stop);
    ensure!(stopped.is_err() && !path.exists(), "stopping a blur didn't stop it");
    ensure!(find("vspipe.exe").is_empty() && find("blur-cli.exe").is_empty(), "blur still runs after it was stopped");
    Ok((format!("two formats, and stopping after {:.1} s", start.elapsed().as_secs_f64()), ()))
}

/// Asks for the newest versions and checks how downloads are checked. Installs nothing.
fn online(report: &Report) -> Result<(String, ())> {
    let file = std::env::temp_dir().join(format!("Afterimage-sum-{}", std::process::id()));
    std::fs::write(&file, "abc")?;
    let sum = crate::online::sha256(&file);
    let _ = std::fs::remove_file(&file);
    // Nothing about this copy may pass as an update: it's no newer, and test copies aren't signed.
    ensure!(crate::update::check(&std::env::current_exe()?, crate::online::VERSION).is_err(), "this program passed as an update");
    ensure!(sum? == "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad", "the checksum of a download would be wrong");
    let said = |r: Result<String>| r.unwrap_or_else(|e| format!("{e:#}"));
    report.note("Newest Afterimage", &said(crate::online::update().map(|v| v.map_or("nothing newer".into(), |r| r.version))));
    report.note("Newest f0e blur", &said(crate::online::newest_blur().map(|b| b.version)));
    let start = Instant::now();
    let answer = file.with_extension("page");
    let status = crate::online::get("https://github.com/robots.txt", &answer, 1_000_000, |_| {}, &AtomicBool::new(false));
    let _ = std::fs::remove_file(&answer);
    let status = status.map_err(|e| Skip(format!("no connection to GitHub: {e:#}")))?;
    ensure!(status == 200, "GitHub answered {status}");
    Ok((format!("GitHub answered in {:.0} ms", ms(start.elapsed())), ()))
}

/// Does what a phone does, from this PC, so Windows doesn't ask about the firewall.
fn phone_page(report: &Report, clip: &Path, folder: PathBuf) -> Result<(String, ())> {
    std::fs::create_dir_all(&folder)?;
    std::fs::copy(clip, folder.join("Replay 1.mp4"))?;
    let told = Arc::new(AtomicBool::new(false));
    let tell = told.clone();
    let work = Work {
        thumb: Box::new(|path| crate::ui::small_png(path).ok()),
        save: Box::new(|source, from, to, how, path, progress, stop| export(source, from, to, how, path, progress, stop)),
        blur: Box::new(Vec::new),
        saved: Box::new(move || tell.store(true, Relaxed)),
    };
    let server = Server::start(&new_key()?, folder.clone(), false, 0, work)?;
    let mut times = Vec::new();
    let mut get = |method: &str, what: &str, header: &str, wanted: u16| -> Result<Vec<u8>> {
        let start = Instant::now();
        let (status, data) = fetch(&server.address, method, what, header).with_context(|| format!("{method} {what}"))?;
        times.push(ms(start.elapsed()));
        ensure!(status == wanted, "{method} {what} gave {status} instead of {wanted}: {}", String::from_utf8_lossy(&data[..data.len().min(200)]));
        Ok(data)
    };
    let name = "Replay%201.mp4";
    ensure!(get("GET", "", "", 200)?.starts_with(b"<!DOCTYPE html>") || get("GET", "", "", 200)?.starts_with(b"<!doctype html>"), "the page isn't there");
    let list: Vec<serde_json::Value> = serde_json::from_slice(&get("GET", "clips", "", 200)?)?;
    ensure!(list.len() == 1, "the list has {} clips instead of 1", list.len());
    let start = Instant::now();
    ensure!(get("GET", &format!("thumb/{name}"), "", 200)?.starts_with(b"\x89PNG"), "the thumbnail isn't a picture");
    report.note("Phone page, thumbnail", &format!("{:.0} ms", ms(start.elapsed())));
    let size = std::fs::metadata(clip)?.len() as usize;
    let start = Instant::now();
    ensure!(get("GET", &format!("clip/{name}"), "", 200)?.len() == size, "the clip came incomplete");
    report.note("Phone page, whole clip", &format!("{:.1} MB in {:.0} ms", size as f64 / 1e6, ms(start.elapsed())));
    ensure!(get("GET", &format!("clip/{name}"), "Range: bytes=100-299\r\n", 206)?.len() == 200, "a part of the clip has the wrong size");
    get("GET", &format!("options/{name}"), "", 200)?;
    get("GET", "clip/..%2Freport.txt", "", 404)?;
    get("POST", &format!("trim/{name}?from=1&to=3&format=nothing"), "", 409)?;
    let mut state: serde_json::Value = serde_json::from_slice(&get("POST", &format!("trim/{name}?from=1&to=3&format=h264&quality=45"), "", 200)?)?;
    let start = Instant::now();
    while state["file"].is_null() {
        ensure!(state["problem"].is_null(), "saving from the phone failed: {}", state["problem"]);
        ensure!(start.elapsed() < seconds(40), "saving from the phone isn't done after 40 s, at {}", state["progress"]);
        sleep(Duration::from_millis(100));
        state = serde_json::from_slice(&get("GET", &format!("saving/{}", state["id"].as_str().unwrap_or_default()), "", 200)?)?;
    }
    let new = folder.join(state["file"].as_str().unwrap_or_default());
    let length = Clip::open(&new)?.seconds();
    ensure!((length - 2.0).abs() < 0.1 && told.load(Relaxed), "the new clip is {length:.2} s long instead of 2 s, or the overlay wasn't told");
    report.note("Phone page, answers", &spread(&times));
    let address = server.address.clone();
    drop(server);
    ensure!(fetch(&address, "GET", "", "").is_err(), "it still answers after it was turned off");
    Ok((format!("page, list, thumbnail, playing, and saving {} from it", state["file"]), ()))
}

fn playback(report: &Report, clip: &Path) -> Result<(String, ())> {
    let start = Instant::now();
    let mut p = Player::open(clip, (1280, 720))?;
    p.play();
    let mut shown: Vec<Instant> = Vec::new();
    let mut cost = Vec::new();
    while start.elapsed() < seconds(4) {
        let asked = Instant::now();
        if let Some((pixels, w, h)) = p.frame()? {
            ensure!(pixels.len() == (w * h * 4) as usize, "a picture has the wrong size");
            cost.push(ms(asked.elapsed()));
            shown.push(Instant::now());
        }
        if let Some(e) = p.error() {
            bail!(e);
        }
        sleep(Duration::from_millis(2));
    }
    let first = shown.first().context("No picture was shown")?;
    report.note("Playback", &format!("first picture after {:.0} ms, {} pictures", ms(*first - start), shown.len()));
    report.note("Playback, between pictures", &spread(&shown.windows(2).map(|t| ms(t[1] - t[0])).collect::<Vec<_>>()));
    report.note("Playback, fetching a picture", &spread(&cost));
    ensure!(p.playing() && p.position() > 1.0, "it doesn't play on: it's at {:.2} s", p.position());
    p.pause();
    p.seek(1.0)?;
    let start = Instant::now();
    while p.frame()?.is_none() {
        ensure!(start.elapsed() < seconds(3), "no picture after moving to another moment");
        sleep(Duration::from_millis(2));
    }
    report.note("Playback, moving to another moment", &format!("{:.0} ms", ms(start.elapsed())));
    ensure!((p.position() - 1.0).abs() < 0.5, "it moved to {:.2} s instead of 1 s", p.position());
    Ok((format!("{} pictures in 4 s", shown.len()), ()))
}

fn own_sound(report: &Report) -> Result<(String, ())> {
    if !present(Kind::System) {
        bail!(Skip("this PC has no sound output".into()));
    }
    let heard = |left_out: u32| -> Result<_> {
        LEFT_OUT.store(left_out, Relaxed);
        let played = std::thread::spawn(|| {
            sleep(Duration::from_millis(700));
            let at = now();
            play_note(1);
            at
        });
        let sound = listen(Kind::System, Duration::from_millis(2200));
        LEFT_OUT.store(0, Relaxed);
        let played = played.join().map_err(|_| anyhow!("The note couldn't be played"))?;
        let (began, samples) = sound?;
        Ok(find_tone(&samples, 440.0).map(|(at, db)| (began as f64 / 1e4 + at * 1000.0 - played as f64 / 1e4, db)))
    };
    let other = find("explorer.exe").first().copied().unwrap_or(4);
    let (late, db) = heard(other)?.context("A note this PC played wasn't heard. Is the sound muted?")?;
    report.note("System sound", &format!("heard {late:.0} ms after it was asked for, {db:.0} dB"));
    match heard(0)? {
        // The note is the same one, so a much weaker trace of it is some other sound.
        Some((_, own)) if own > db - 20.0 => bail!("this program's own sound is recorded too, at {own:.0} dB"),
        _ => Ok(("this program's own sound is left out".into(), ())),
    }
}

fn microphone(_: &Report) -> Result<(String, ())> {
    if !present(Kind::Microphone) {
        bail!(Skip("this PC has no microphone".into()));
    }
    let (_, samples) = listen(Kind::Microphone, seconds(2))?;
    let length = samples.len() as f64 / 2.0 / RATE as f64;
    ensure!(length > 1.5, "only {length:.2} s of 2 s arrived");
    Ok((format!("{length:.2} s, loudest {:.0} dB", peak_db(&samples)), ()))
}

/// Reads one track of a clip back, each piece with its time.
fn decode(clip: &Path, format: windows::core::GUID, mut each: impl FnMut(i64, &[u8], (u32, u32))) -> Result<()> {
    unsafe {
        let mut attributes = None;
        MFCreateAttributes(&mut attributes, 1)?;
        let attributes = attributes.context("Windows gave no attributes")?;
        attributes.SetUINT32(&MF_SOURCE_READER_ENABLE_VIDEO_PROCESSING, 1)?;
        let reader = MFCreateSourceReaderFromURL(&HSTRING::from(clip), &attributes)?;
        let (stream, major) = if format == MFAudioFormat_Float {
            (MF_SOURCE_READER_FIRST_AUDIO_STREAM, MFMediaType_Audio)
        } else {
            (MF_SOURCE_READER_FIRST_VIDEO_STREAM, MFMediaType_Video)
        };
        let stream = stream.0 as u32;
        let kind = MFCreateMediaType()?;
        kind.SetGUID(&MF_MT_MAJOR_TYPE, &major)?;
        kind.SetGUID(&MF_MT_SUBTYPE, &format)?;
        reader.SetCurrentMediaType(stream, None, &kind)?;
        let size = reader.GetCurrentMediaType(stream)?.GetUINT64(&MF_MT_FRAME_SIZE).unwrap_or(0);
        loop {
            let (mut flags, mut time, mut sample) = (0, 0, None);
            reader.ReadSample(stream, 0, None, Some(&mut flags), Some(&mut time), Some(&mut sample))?;
            if let Some(s) = sample {
                each(time, &crate::encoder::bytes_of(&s.ConvertToContiguousBuffer()?)?, ((size >> 32) as u32, size as u32));
            }
            if flags & MF_SOURCE_READERF_ENDOFSTREAM.0 as u32 != 0 {
                return Ok(());
            }
        }
    }
}

/// Plays a note and looks for this program's own track in the clip, with the note in it.
fn own_track(report: &Report, folder: &Path) -> Result<(String, ())> {
    if !present(Kind::System) {
        bail!(Skip("this PC has no sound output".into()));
    }
    LEFT_OUT.store(find("explorer.exe").first().copied().unwrap_or(4), Relaxed);
    let recorded = (|| {
        let r = Recorder::start(Settings { max_height: 720, app_sounds: true, ..settings(false) }, folder);
        r.until("Instant Replay", 10, |e| e.status().buffered > 0.5)?;
        play_note(8);
        r.engine.send(Command::Save);
        r.file(20)
    })();
    LEFT_OUT.store(0, Relaxed);
    let (path, length) = recorded?;
    let mut clip = Clip::open(&path)?;
    let names: Vec<_> = clip.sounds().into_iter().map(|s| s.0).collect();
    report.note("Sound tracks with each app on its own", &names.join(", "));
    let usual = crate::logic::usual_sounds(names.iter().map(String::as_str));
    let mine = usual.iter().position(|v| *v == 0).context("no app got a track of its own")?;
    let alone = folder.join("One app.mp4");
    let only: Vec<_> = (0..names.len()).map(|i| if i == mine { 100 } else { 0 }).collect();
    clip.save(None, 0.0, length, &only, &alone)?;
    let mut samples = Vec::new();
    decode(&alone, MFAudioFormat_Float, |_, data, _| samples.extend(data.as_chunks::<4>().0.iter().map(|b| f32::from_le_bytes(*b))))?;
    find_tone(&samples, 440.0).context("the note isn't in the app's track")?;
    Ok((format!("{} has the note", names[mine]), ()))
}

/// What can be tried without a game: turning pictures, and whether OBS's hook is there.
fn game_capture(report: &Report) -> Result<(String, ())> {
    crate::obs::try_turning()?;
    crate::duplication::try_pointer()?;
    let found = crate::obs::folder();
    report.note("OBS's game capture hook", &found.map_or("not installed".into(), |f| f.display().to_string()));
    Ok(("pictures are turned the right way up and get the mouse pointer; the hook itself needs a game".into(), ()))
}

/// Shows a white flash and plays a note at the same moment, then looks how far apart they are in the clip.
fn in_step(report: &Report, folder: &Path, motion: &AtomicU8) -> Result<(String, ())> {
    if !present(Kind::System) {
        bail!(Skip("this PC has no sound output".into()));
    }
    LEFT_OUT.store(find("explorer.exe").first().copied().unwrap_or(4), Relaxed);
    let recorded = (|| {
        let r = Recorder::start(Settings { max_height: 720, ..settings(false) }, folder);
        r.until("Instant Replay", 10, |e| e.status().buffered > 0.5)?;
        motion.store(BLACK, Relaxed);
        sleep(seconds(1));
        motion.store(WHITE, Relaxed);
        play_note(1);
        motion.store(MOVING, Relaxed);
        sleep(seconds(1));
        r.engine.send(Command::Save);
        r.file(20)
    })();
    LEFT_OUT.store(0, Relaxed);
    motion.store(MOVING, Relaxed);
    let (clip, _) = recorded?;
    let (mut dark, mut flash) = (false, None);
    decode(&clip, MFVideoFormat_RGB32, |time, pixels, (w, h)| {
        let (w, h) = (w as usize, h as usize);
        let spots = (0..64).map(|i| (w * (28 + i % 8) / 64, h * (28 + i / 8) / 64));
        let light = spots.filter_map(|(x, y)| pixels.get((y * w + x) * 4 + 1)).map(|v| *v as u32).sum::<u32>() / 64;
        dark |= light < 30;
        if dark && light > 200 {
            flash.get_or_insert(time);
        }
    })?;
    let (mut began, mut samples) = (None, Vec::new());
    decode(&clip, MFAudioFormat_Float, |time, data, _| {
        began.get_or_insert(time);
        samples.extend(data.as_chunks::<4>().0.iter().map(|b| f32::from_le_bytes(*b)));
    })?;
    let flash = flash.context("The flash isn't in the clip")? as f64 / 1e4;
    let (at, _) = find_tone(&samples, 440.0).context("The note isn't in the clip")?;
    let late = began.unwrap_or(0) as f64 / 1e4 + at * 1000.0 - flash;
    report.note("Sound against the picture", &format!("{late:.0} ms later, with the time Windows takes to start a note in it"));
    ensure!(late.abs() < 200.0, "the sound is {late:.0} ms away from the picture");
    Ok((format!("{late:.0} ms apart"), ()))
}

fn changing(report: &Report, folder: &Path) -> Result<(String, ())> {
    let s = settings(false);
    let tracks = s.system_sound as usize;
    let r = Recorder::start(s.clone(), folder);
    r.until("Instant Replay", 10, |e| e.status().buffered > 1.0)?;
    r.engine.send(Command::Change(Settings { replay_seconds: 30, ..s.clone() }));
    sleep(Duration::from_millis(500));
    ensure!(r.engine.status().buffered > 1.0, "a new length threw away the footage");
    let new = Settings { fps: 30, max_height: 720, ..s };
    // During a recording the change waits until it ends.
    r.engine.send(Command::Record);
    r.until("The recording", 5, |e| e.status().recording.is_some_and(|s| s > 0.0))?;
    let info = r.engine.status().info;
    r.engine.send(Command::Change(new));
    sleep(seconds(2));
    ensure!(r.engine.status().info == info, "the change didn't wait for the recording");
    r.engine.send(Command::Record);
    let (path, length) = r.file(20)?;
    check(report, "Recording before the change", &path, length, 0.5, tracks)?;
    let took = r.until("Starting with the new settings", 10, |e| {
        let s = e.status();
        s.info.contains("30 fps") && (0.5..5.0).contains(&s.buffered)
    })?;
    sleep(seconds(2));
    let buffered = r.engine.status().buffered;
    r.engine.send(Command::Save);
    let (path, _) = r.file(20)?;
    check(report, "Clip after the change", &path, buffered, 1.0, tracks)?;
    let c = Clip::open(&path)?;
    ensure!(c.config().height <= 720, "the picture is still {} high", c.config().height);
    let rate = c.frames() as f64 / c.seconds();
    ensure!((20.0..33.0).contains(&rate), "{rate:.1} fps instead of 30");
    r.no_errors()?;
    Ok((format!("footage with the new settings after {:.0} ms", ms(took)), ()))
}

fn again_and_again(report: &Report, folder: &Path) -> Result<(String, ())> {
    let r = Recorder::start(Settings { replay_on: false, ..settings(false) }, folder);
    let meter = Meter::new(std::process::id())?;
    let (mut starts, mut stops, mut seen) = (Vec::new(), Vec::new(), Vec::new());
    for _ in 0..10 {
        r.engine.send(Command::Replay(true));
        starts.push(ms(r.until("Starting", 8, |e| e.status().buffered > 0.0)?));
        r.engine.send(Command::Replay(false));
        stops.push(ms(r.until("Stopping", 8, |e| e.status().info.is_empty())?));
        sleep(Duration::from_millis(300)); // Windows gives graphics memory back a little later
        let (threads, handles) = meter.counts();
        seen.push((meter.private_mb(), threads, handles, meter.graphics_mb()));
    }
    r.no_errors()?;
    let text: Vec<_> = seen.iter().map(|s| format!("{:.0} MB/{}/{}/{:.0} MB", s.0, s.1, s.2, s.3)).collect();
    report.note("After each stop, RAM/threads/handles/graphics memory", &text.join(", "));
    report.note("Starting", &spread(&starts));
    report.note("Stopping", &spread(&stops));
    // The first rounds fill caches that stay.
    let (early, late) = (seen[3], seen[9]);
    ensure!(late.1 <= early.1 + 6, "threads are left behind: {} became {}", early.1, late.1);
    ensure!(late.2 <= early.2 + 60, "handles are left behind: {} became {}", early.2, late.2);
    ensure!(late.0 <= early.0 + 60.0, "memory is left behind: {:.0} MB became {:.0} MB", early.0, late.0);
    // Windows itself keeps one picture's worth for every start.
    let (_, _, w, h) = monitor_area(active_monitor());
    let expected = 6.0 * (w * h * 4) as f64 / 1e6;
    ensure!(late.3 <= early.3 + expected * 1.2, "more graphics memory is left behind than Windows keeps: {:.0} MB became {:.0} MB", early.3, late.3);
    Ok((String::new(), ()))
}

/// Captures without the rest of the recorder, to find a way of closing that leaves nothing behind.
/// `shrink`: swaps the buffers for tiny ones before closing.
fn session(gpu: &Gpu, item: &GraphicsCaptureItem, shrink: bool) -> Result<()> {
    let format = DirectXPixelFormat::B8G8R8A8UIntNormalized;
    let pool = Direct3D11CaptureFramePool::CreateFreeThreaded(&gpu.winrt, format, 3, item.Size()?)?;
    let session = pool.CreateCaptureSession(item)?;
    session.StartCapture()?;
    let take = || -> Result<()> {
        sleep(Duration::from_millis(150));
        while let Ok(frame) = pool.TryGetNextFrame() {
            frame.Close()?;
        }
        Ok(())
    };
    take()?;
    if shrink {
        pool.Recreate(&gpu.winrt, format, 1, SizeInt32 { Width: 16, Height: 16 })?;
        take()?;
    }
    session.Close()?;
    Ok(pool.Close()?)
}

/// Starts and stops each part by itself, to see which one keeps graphics memory.
fn parts(report: &Report, clip: Option<PathBuf>) -> Result<(String, ())> {
    let meter = Meter::new(std::process::id())?;
    let (gpu, item) = (Gpu::new()?, item_for(Target::Screen(active_monitor()))?);
    let config = || VideoConfig::new(Codec::H264, 1920, 1080, 60);
    let device = || Gpu::new().map(drop);
    let converter = || Converter::new(&Gpu::new()?, 1920, 1080, 60).map(drop);
    let encoder = || Encoder::new(Gpu::new()?, config(), 12_000_000, Effort::Best, Arc::default(), |_| {}).map(drop);
    let picture = || duplicate(active_monitor()).map(drop);
    let whole = || {
        let o = Options { target: Shared(Target::Screen(active_monitor())), game: None, fps: 60, codec: Codec::H264, max_height: u32::MAX, quality: Quality::High, bitrate: 0, effort: Effort::Best, pointer: true, measure: false };
        let c = Capture::start(&o, Arc::default(), |_| {}, |_| {})?;
        sleep(Duration::from_millis(300));
        c.stop();
        Ok(())
    };
    let player = || match &clip {
        Some(c) => {
            let p = Player::open(c, (1280, 720))?;
            sleep(Duration::from_millis(300));
            drop(p);
            Ok(())
        }
        None => Ok(()),
    };
    let all: [(&str, &dyn Fn() -> Result<()>); 10] = [
        ("graphics device", &device),
        ("converter", &converter),
        ("encoder", &encoder),
        ("screenshot", &picture),
        ("capture", &|| session(&Gpu::new()?, &item_for(Target::Screen(active_monitor()))?, false)),
        ("capture, buffers made tiny first", &|| session(&Gpu::new()?, &item_for(Target::Screen(active_monitor()))?, true)),
        ("capture of the same screen object", &|| session(&Gpu::new()?, &item, false)),
        ("capture on the same graphics device", &|| session(&gpu, &item_for(Target::Screen(active_monitor()))?, false)),
        ("whole recording", &whole),
        ("player", &player),
    ];
    let mut kept = Vec::new();
    for (name, part) in all {
        let mut seen = Vec::new();
        for _ in 0..5 {
            part().with_context(|| name.to_string())?;
            sleep(Duration::from_millis(300));
            seen.push(meter.graphics_mb());
        }
        let text: Vec<_> = seen.iter().map(|m| format!("{m:.0}")).collect();
        report.note(&format!("Graphics memory after each {name}"), &format!("{} MB", text.join(", ")));
        // The first one loads the driver's own things, which stay. Windows keeps some for each capture, whatever we do so far.
        if seen[4] > seen[0] + 12.0 && !name.contains("captur") && name != "whole recording" {
            kept.push(format!("{name} {:+.0} MB", seen[4] - seen[0]));
        }
    }
    ensure!(kept.is_empty(), "kept after 4 more times: {}", kept.join(", "));
    Ok((String::new(), ()))
}

fn quitting(report: &Report, folder: &Path) -> Result<(String, ())> {
    let s = settings(false);
    let tracks = s.system_sound as usize;
    let r = Recorder::start(s, folder);
    r.engine.send(Command::Record);
    r.until("The recording", 10, |e| e.status().recording.is_some_and(|s| s > 3.0))?;
    let recorded = r.engine.status().recording.unwrap_or(0.0);
    // A clip that's still being saved has to be finished too.
    r.engine.send(Command::Save);
    let start = Instant::now();
    r.engine.quit();
    let took = ms(start.elapsed());
    let (mut clips, mut recordings) = (0, Vec::new());
    for e in r.events.try_iter() {
        match e {
            Event::Recorded(p, _) => recordings.push(p),
            Event::Saved(..) => clips += 1,
            Event::Error(e) => bail!(e),
            Event::Screenshot(_) | Event::Session(..) | Event::Bookmarked(_) => {}
        }
    }
    ensure!(recordings.len() == 1 && clips == 1, "{} recordings and {clips} clips were finished instead of one each", recordings.len());
    check(report, "Recording at the end", &recordings[0], recorded, 1.0, tracks)?;
    Ok((format!("{took:.0} ms"), ()))
}

fn long(report: &Report, folder: &Path) -> Result<(String, ())> {
    let fps = refresh_rate(active_monitor()).clamp(24, 240);
    let s = Settings { fps, replay_seconds: 20, ..settings(present(Kind::Microphone)) };
    let tracks = s.system_sound as usize + s.microphone as usize;
    let r = Recorder::start(s, folder);
    r.engine.send(Command::Record);
    r.until("The recording", 10, |e| e.status().recording.is_some_and(|s| s > 0.0))?;
    let growth = measure(report, "Long recording", 70, 30)?;
    let bytes = r.engine.replay_bytes() as f64 / 1e6;
    report.note("Long recording, replay footage in RAM", &format!("{bytes:.1} MB for {:.1} s", r.engine.status().buffered));
    let recorded = r.engine.status().recording.context("The recording stopped by itself")?;
    r.engine.send(Command::Record);
    let (path, _) = r.file(30)?;
    r.no_errors()?;
    check(report, "Long recording", &path, recorded, 1.0, tracks)?;
    ensure!(growth < 20.0, "RAM grows {growth:.1} MB a minute");
    Ok((format!("{fps} fps, RAM grows {growth:.1} MB a minute"), ()))
}

/// Where the test's clips go. Only set once this test made it, so nobody's files are ever in it.
static FOLDER: OnceLock<PathBuf> = OnceLock::new();

fn make_folder() -> Result<PathBuf> {
    let folder = clips_folder()?.join(format!("Autotest {}", local_time()));
    std::fs::create_dir(&folder)?;
    Ok(FOLDER.get_or_init(|| folder).clone())
}

/// Deletes the test's clips.
pub fn clean_up(report: &Report) {
    if let Some(Err(e)) = FOLDER.get().map(std::fs::remove_dir_all) {
        report.fail("Deleting the test's clips", &format!("{e}"));
    }
}

/// Tests everything but the interface. Hands over one clip for the interface's own tests; `clean_up` deletes it.
pub fn run(report: &Report) -> Option<PathBuf> {
    let started = Instant::now();
    let folder = match start_media_foundation().and_then(|_| make_folder()) {
        Ok(f) => f,
        Err(e) => {
            report.fail("Getting ready", &format!("{e:#}"));
            return None;
        }
    };
    step(report, "This PC", 20, pc);
    step(report, "Nothing capturing", 20, |r| {
        let other = compare(r, "while this test does nothing", 8);
        measure(r, "Nothing capturing", 8, 2)?;
        let _ = other.join();
        Ok((String::new(), ()))
    });
    let motion = Motion::start(active_monitor());
    step(report, "Only the test's moving picture", 15, |r| measure(r, "Only the moving picture", 5, 1).map(|_| (String::new(), ())));
    let refresh = refresh_rate(active_monitor()).clamp(24, 240);
    for codec in [Codec::H264, Codec::Hevc, Codec::Av1] {
        step(report, &format!("Capturing {} at 60 fps", codec.name()), 40, move |r| mode(r, codec, 60, 10));
        if refresh > 61 {
            step(report, &format!("Capturing {} at {refresh} fps", codec.name()), 40, move |r| mode(r, codec, refresh, 10));
        }
    }
    let f = folder.clone();
    let clip = step(report, "Instant Replay, recording, clip and screenshot", 90, move |r| together(r, &f));
    if let Some(c) = &clip {
        let (source, f) = (c.clone(), folder.clone());
        step(report, "Trimming", 20, move |r| trimming(r, &source, &f));
        let (c, f) = (c.clone(), folder.clone());
        step(report, "Converting", 90, move |r| converting(r, &c, &f));
        let (source, f) = (clip.clone().unwrap(), folder.clone());
        step(report, "Saving as GIF and MP3", 60, move |r| gif_and_mp3(r, &source, &f));
        let (source, f) = (clip.clone().unwrap(), folder.clone());
        step(report, "Keys on a clip", 60, move |r| keys_on_a_clip(r, &source, &f));
        let (source, f) = (clip.clone().unwrap(), folder.clone());
        step(report, "Blur", 180, move |r| blurring(r, &source, &f));
        let source = clip.clone().unwrap();
        let f = folder.join("phone");
        step(report, "Phone page", 60, move |r| phone_page(r, &source, f));
    } else {
        report.skip("Trimming and converting", "there's no clip to trim");
    }
    if let Some(c) = clip.clone() {
        step(report, "Playback", 20, move |r| playback(r, &c));
    } else {
        report.skip("Playback", "there's no clip to play");
    }
    step(report, "Downloading safely", 60, online);
    step(report, "System sound", 20, own_sound);
    step(report, "Microphone", 15, microphone);
    let (f, show) = (folder.clone(), motion.show.clone());
    step(report, "Sound and picture together", 40, move |r| in_step(r, &f, &show));
    let f = folder.clone();
    step(report, "An app on a track of its own", 40, move |r| own_track(r, &f));
    step(report, "Game capture with OBS", 20, game_capture);
    let f = folder.clone();
    step(report, "Changing settings while running", 60, move |r| changing(r, &f));
    let f = folder.clone();
    step(report, "A whole session with a bookmark", 60, move |r| whole_session(r, &f));
    let f = folder.clone();
    step(report, "Starting and stopping 10 times", 60, move |r| again_and_again(r, &f));
    let c = clip.clone();
    step(report, "Graphics memory of each part", 90, move |r| parts(r, c));
    let f = folder.clone();
    step(report, "Quitting during a recording", 45, move |r| quitting(r, &f));
    let other = compare(report, "during the long recording", 60);
    let f = folder.clone();
    step(report, "Long recording", 120, move |r| long(r, &f));
    let _ = other.join();
    drop(motion);
    report.note("The recorder's part took", &format!("{:.0} s", started.elapsed().as_secs_f64()));
    clip
}
