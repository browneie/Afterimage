use crate::{
    encoder::Aac,
    media::{RATE, SECOND, Timeline},
    system::{self, now},
};
use anyhow::{Context, Result, bail};
use std::{
    sync::{
        Arc, Condvar, Mutex,
        atomic::{AtomicBool, AtomicU32, Ordering::Relaxed},
        mpsc,
    },
    time::{Duration, Instant},
};
use windows::{
    Win32::{
        Foundation::{CloseHandle, HANDLE},
        Media::{Audio::{*, Endpoints::IAudioMeterInformation}, MediaFoundation::MFAudioFormat_Float},
        System::{
            Com::{BLOB, CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree, StructuredStorage::*},
            Threading::{CreateEventW, WaitForSingleObject},
            Variant::VT_BLOB,
        },
    },
    core::{IUnknown, Interface, Ref, implement},
};

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Kind {
    /// Everything the PC plays, except this program.
    System,
    Microphone,
    /// One app and the programs it started, by its process and its track's name.
    App(u32, &'static str),
}

impl Kind {
    pub fn name(self) -> &'static str {
        match self {
            Kind::System => "System",
            Kind::Microphone => "Microphone",
            Kind::App(_, name) => name,
        }
    }
}

#[implement(IActivateAudioInterfaceCompletionHandler)]
struct Done(Arc<(Mutex<bool>, Condvar)>);

impl IActivateAudioInterfaceCompletionHandler_Impl for Done_Impl {
    fn ActivateCompleted(&self, _: Ref<IActivateAudioInterfaceAsyncOperation>) -> windows::core::Result<()> {
        *self.0.0.lock().unwrap() = true;
        self.0.1.notify_all();
        Ok(())
    }
}

/// The program whose sound isn't recorded, instead of this one: the test plays a note itself. 0 for this one.
pub static LEFT_OUT: AtomicU32 = AtomicU32::new(0);

fn left_out() -> u32 {
    match LEFT_OUT.load(Relaxed) {
        0 => std::process::id(),
        other => other,
    }
}

/// The most apps that get a track of their own.
pub const MOST_APPS: usize = 8;

/// The apps that make sound right now and aren't in `known` yet.
pub fn new_apps(known: &[Kind]) -> Result<Vec<Kind>> {
    let programs = system::programs();
    // A browser's or Discord's helpers count as the app.
    let top = |mut id: u32| {
        // Numbers are used again, so parents could go round in a circle.
        for _ in 0..16 {
            match programs.get(&id).and_then(|me| programs.get(&me.0).map(|up| (me.0, up.1.eq_ignore_ascii_case(&me.1)))) {
                Some((up, true)) if up != id => id = up,
                _ => break,
            }
        }
        id
    };
    let mut found: Vec<Kind> = Vec::new();
    for id in loud_programs()? {
        let id = top(id);
        let same = |k: &Kind| matches!(k, Kind::App(other, _) if *other == id);
        if id == 0 || id == top(left_out()) || known.iter().chain(&found).any(same) || known.len() + found.len() >= MOST_APPS {
            continue;
        }
        let name = system::program_name(id).unwrap_or_else(|| "App".into());
        let taken = |n: &str| ["System", "Microphone"].contains(&n) || known.iter().chain(&found).any(|k| k.name().eq_ignore_ascii_case(n));
        let name = (1..).map(|n| if n == 1 { name.clone() } else { format!("{name} {n}") }).find(|n| !taken(n)).unwrap();
        found.push(Kind::App(id, lasting(name)));
    }
    Ok(found)
}

/// Track names are used everywhere at once. There are only as many as there are apps.
fn lasting(name: String) -> &'static str {
    static NAMES: Mutex<Vec<&'static str>> = Mutex::new(Vec::new());
    let mut names = NAMES.lock().unwrap();
    names.iter().find(|n| **n == name).copied().unwrap_or_else(|| {
        names.push(name.leak());
        names.last().unwrap()
    })
}

fn loud_programs() -> Result<Vec<u32>> {
    let mut found = Vec::new();
    unsafe {
        let list: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
        let devices = list.EnumAudioEndpoints(eRender, DEVICE_STATE_ACTIVE)?;
        for d in 0..devices.GetCount()? {
            // One device that doesn't answer doesn't keep the others from being heard.
            let Ok(sessions) = devices.Item(d).and_then(|d| d.Activate::<IAudioSessionManager2>(CLSCTX_ALL, None)).and_then(|m| m.GetSessionEnumerator()) else { continue };
            for i in 0..sessions.GetCount()? {
                let one = || -> windows::core::Result<_> {
                    let session = sessions.GetSession(i)?;
                    Ok((session.cast::<IAudioSessionControl2>()?.GetProcessId()?, session.cast::<IAudioMeterInformation>()?.GetPeakValue()?))
                };
                // About -50 dB: it's really making sound, not only holding on to it.
                if let Ok((id, peak)) = one() && id != 0 && peak > 0.003 && !found.contains(&id) {
                    found.push(id);
                }
            }
        }
    }
    Ok(found)
}

/// The sound of one program, or of all but one. Needs Windows 10 2004.
fn programs(id: u32, mode: PROCESS_LOOPBACK_MODE) -> Result<IAudioClient> {
    unsafe {
        let mut params = AUDIOCLIENT_ACTIVATION_PARAMS {
            ActivationType: AUDIOCLIENT_ACTIVATION_TYPE_PROCESS_LOOPBACK,
            Anonymous: AUDIOCLIENT_ACTIVATION_PARAMS_0 {
                ProcessLoopbackParams: AUDIOCLIENT_PROCESS_LOOPBACK_PARAMS {
                    TargetProcessId: id,
                    ProcessLoopbackMode: mode,
                },
            },
        };
        let mut value = PROPVARIANT::default();
        let inner = &mut *value.Anonymous.Anonymous;
        inner.vt = VT_BLOB;
        inner.Anonymous.blob = BLOB { cbSize: size_of_val(&params) as u32, pBlobData: &raw mut params as *mut u8 };
        // It points at `params`, which isn't Windows' to free.
        let value = std::mem::ManuallyDrop::new(value);
        let done = Arc::new((Mutex::new(false), Condvar::new()));
        let handler: IActivateAudioInterfaceCompletionHandler = Done(done.clone()).into();
        let operation = ActivateAudioInterfaceAsync(VIRTUAL_AUDIO_DEVICE_PROCESS_LOOPBACK, &IAudioClient::IID, Some(&*value), &handler)?;
        let wait = done.1.wait_timeout_while(done.0.lock().unwrap(), Duration::from_secs(5), |d| !*d).unwrap();
        if wait.1.timed_out() {
            bail!("Windows took too long to open the sound");
        }
        let (mut result, mut client): (_, Option<IUnknown>) = Default::default();
        operation.GetActivateResult(&mut result, &mut client)?;
        result.ok()?;
        Ok(client.context("Windows gave no sound")?.cast()?)
    }
}

struct Stream {
    client: IAudioClient,
    capture: IAudioCaptureClient,
    event: HANDLE,
    /// The device it listens to. None when it's every program's sound, wherever that's played.
    device: Option<String>,
}

impl Drop for Stream {
    fn drop(&mut self) {
        unsafe {
            let _ = self.client.Stop();
            let _ = CloseHandle(self.event);
        }
    }
}

fn start((client, device): (IAudioClient, Option<String>), flags: u32) -> Result<Stream> {
    let format = WAVEFORMATEXTENSIBLE {
        Format: WAVEFORMATEX {
            // WAVE_FORMAT_EXTENSIBLE
            wFormatTag: 0xFFFE,
            nChannels: 2,
            nSamplesPerSec: RATE as u32,
            nAvgBytesPerSec: RATE as u32 * 8,
            nBlockAlign: 8,
            wBitsPerSample: 32,
            cbSize: 22,
        },
        Samples: WAVEFORMATEXTENSIBLE_0 { wValidBitsPerSample: 32 },
        dwChannelMask: 3,
        SubFormat: MFAudioFormat_Float,
    };
    let flags = flags | AUDCLNT_STREAMFLAGS_EVENTCALLBACK;
    let convert = AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY;
    unsafe {
        let open = |flags| client.Initialize(AUDCLNT_SHAREMODE_SHARED, flags, SECOND / 5, 0, &raw const format as *const _, None);
        open(flags | convert).or_else(|_| open(flags))?;
        let event = CreateEventW(None, false, false, None)?;
        let result = client.SetEventHandle(event).and_then(|_| client.GetService()).and_then(|c| client.Start().map(|_| c));
        match result {
            Ok(capture) => Ok(Stream { client, capture, event, device }),
            Err(e) => {
                let _ = CloseHandle(event);
                Err(e.into())
            }
        }
    }
}

fn default_device(kind: Kind) -> Result<(IMMDevice, String)> {
    unsafe {
        let list: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
        let (flow, missing) = match kind {
            Kind::System => (eRender, "This PC has no sound output"),
            Kind::Microphone => (eCapture, "This PC has no microphone"),
            Kind::App(..) => bail!("An app isn't a device"),
        };
        let device = list.GetDefaultAudioEndpoint(flow, eConsole).context(missing)?;
        let id = device.GetId()?;
        let name = id.to_string();
        CoTaskMemFree(Some(id.0 as _));
        Ok((device, name?))
    }
}

pub fn present(kind: Kind) -> bool {
    default_device(kind).is_ok()
}

fn device(kind: Kind) -> Result<(IAudioClient, Option<String>)> {
    let (device, id) = default_device(kind)?;
    Ok((unsafe { device.Activate(CLSCTX_ALL, None)? }, Some(id)))
}

fn open(kind: Kind) -> Result<Stream> {
    match kind {
        Kind::System => programs(left_out(), PROCESS_LOOPBACK_MODE_EXCLUDE_TARGET_PROCESS_TREE)
            .and_then(|c| start((c, None), AUDCLNT_STREAMFLAGS_LOOPBACK))
            .or_else(|_| start(device(kind)?, AUDCLNT_STREAMFLAGS_LOOPBACK)),
        Kind::Microphone => start(device(kind)?, 0),
        Kind::App(id, _) => start((programs(id, PROCESS_LOOPBACK_MODE_INCLUDE_TARGET_PROCESS_TREE)?, None), AUDCLNT_STREAMFLAGS_LOOPBACK),
    }
}

impl Stream {
    fn read(&self, mut on_sound: impl FnMut(i64, &[f32])) -> Result<()> {
        unsafe {
            WaitForSingleObject(self.event, 100);
            while self.capture.GetNextPacketSize()? > 0 {
                let (mut data, mut frames, mut flags, mut time) = (std::ptr::null_mut(), 0, 0, 0);
                self.capture.GetBuffer(&mut data, &mut frames, &mut flags, None, Some(&mut time))?;
                let count = frames as usize * 2;
                let samples = if flags & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32 != 0 || data.is_null() {
                    vec![0.0; count]
                } else {
                    std::slice::from_raw_parts(data as *const f32, count).to_vec()
                };
                self.capture.ReleaseBuffer(frames)?;
                let unknown = time == 0 || flags & AUDCLNT_BUFFERFLAGS_TIMESTAMP_ERROR.0 as u32 != 0;
                let pts = if unknown { now() - frames as i64 * SECOND / RATE } else { time as i64 };
                on_sound(pts, &samples);
            }
        }
        Ok(())
    }
}

/// Listens for a while and hands over the raw sound, with when it began.
pub fn listen(kind: Kind, length: Duration) -> Result<(i64, Vec<f32>)> {
    std::thread::spawn(move || {
        unsafe { CoInitializeEx(None, COINIT_MULTITHREADED).ok()? };
        let stream = open(kind)?;
        let start = Instant::now();
        let (mut first, mut all) = (None, Vec::new());
        while start.elapsed() < length {
            stream.read(|pts, s| {
                first.get_or_insert(pts);
                all.extend_from_slice(s);
            })?;
        }
        Ok((first.unwrap_or_default(), all))
    })
    .join()
    .unwrap()
}

pub struct AudioCapture {
    stop: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl AudioCapture {
    /// Calls `on_packet` with the track's start time, the packet's number and the AAC data.
    pub fn start(kind: Kind, on_packet: impl Fn(i64, i64, &[u8]) + Send + 'static, on_error: impl Fn(String) + Send + 'static) -> Result<Self> {
        let stop = Arc::new(AtomicBool::new(false));
        let stopping = stop.clone();
        let (send, ready) = mpsc::channel();
        let thread = std::thread::spawn(move || {
            let opened = (|| -> Result<_> {
                unsafe { CoInitializeEx(None, COINIT_MULTITHREADED).ok()? };
                Ok((open(kind)?, Aac::new()?))
            })();
            let (stream, mut aac) = match opened {
                // Nobody's waiting any more when it took too long.
                Ok(x) if send.send(Ok(())).is_ok() => x,
                Ok(_) => return,
                Err(e) => {
                    let _ = send.send(Err(e));
                    return;
                }
            };
            let mut stream = Some(stream);
            let mut timeline = Timeline::default();
            let mut index = 0;
            let mut checked = Instant::now();
            timeline.fill(now());
            while !stopping.load(Relaxed) {
                let result = match &stream {
                    Some(s) => s.read(|pts, samples| timeline.add(pts, samples)),
                    None => {
                        std::thread::sleep(Duration::from_secs(1));
                        stream = open(kind).ok();
                        Ok(())
                    }
                };
                if result.is_err() {
                    // Headphones were unplugged, for one. The new device is opened next time round.
                    stream = None;
                } else if checked.elapsed() > Duration::from_secs(2) {
                    checked = Instant::now();
                    let old = stream.as_ref().and_then(|s| s.device.as_ref());
                    if old.is_some_and(|old| default_device(kind).is_ok_and(|(_, new)| new != *old)) {
                        stream = open(kind).ok();
                    }
                }
                timeline.fill(now());
                let origin = timeline.origin().unwrap();
                match aac.encode(&timeline.take()) {
                    Ok(packets) => {
                        for p in packets {
                            on_packet(origin, index, &p);
                            index += 1;
                        }
                    }
                    Err(e) => return on_error(format!("{} sound stopped: {e:#}", kind.name())),
                }
            }
        });
        ready.recv_timeout(Duration::from_secs(8)).context("Opening the sound took too long")??;
        Ok(Self { stop, thread: Some(thread) })
    }
}

impl Drop for AudioCapture {
    fn drop(&mut self) {
        self.stop.store(true, Relaxed);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

/// Plays a quiet note, for the test to record.
pub fn play_note(seconds: u32) {
    let frames = RATE as u32 * seconds;
    let mut wav = Vec::new();
    wav.extend(b"RIFF");
    wav.extend((36 + frames * 2).to_le_bytes());
    wav.extend(b"WAVEfmt ");
    wav.extend(16u32.to_le_bytes());
    wav.extend([1, 0, 1, 0]);
    wav.extend((RATE as u32).to_le_bytes());
    wav.extend((RATE as u32 * 2).to_le_bytes());
    wav.extend([2, 0, 16, 0]);
    wav.extend(b"data");
    wav.extend((frames * 2).to_le_bytes());
    let step = 440.0 * std::f64::consts::TAU / RATE as f64;
    wav.extend((0..frames).flat_map(|i| (((i as f64 * step).sin() * 1600.0) as i16).to_le_bytes()));
    unsafe {
        let _ = PlaySoundW(windows::core::PCWSTR(wav.as_ptr() as _), None, SND_MEMORY | SND_SYNC | SND_NODEFAULT);
    }
}
