use crate::{
    gpu::{Gpu, pack, texture_in},
    media::{Codec, Frame, Params, RATE, SECOND, VideoConfig, to_mp4},
    settings::Effort,
    system::Shared,
};
use anyhow::{Result, anyhow, bail, ensure};
use std::{
    collections::VecDeque,
    mem::ManuallyDrop,
    sync::{
        Arc, Condvar, Mutex,
        atomic::{AtomicBool, Ordering::Relaxed},
    },
    time::Duration,
};
use windows::{
    Win32::{
        Graphics::{Direct3D11::ID3D11Texture2D, Dxgi::Common::DXGI_FORMAT_NV12},
        Media::MediaFoundation::*,
        System::{Com::CoTaskMemFree, Variant::VARIANT},
    },
    core::{GUID, Interface, PWSTR},
};

pub fn start_media_foundation() -> Result<()> {
    unsafe { MFStartup(MF_VERSION, MFSTARTUP_FULL)? };
    Ok(())
}

pub fn video_type(format: &GUID, width: u32, height: u32, fps: u32) -> Result<IMFMediaType> {
    unsafe {
        let t = MFCreateMediaType()?;
        t.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
        t.SetGUID(&MF_MT_SUBTYPE, format)?;
        t.SetUINT64(&MF_MT_FRAME_SIZE, pack(width, height))?;
        t.SetUINT64(&MF_MT_FRAME_RATE, pack(fps, 1))?;
        t.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, pack(1, 1))?;
        t.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
        t.SetUINT32(&MF_MT_YUV_MATRIX, MFVideoTransferMatrix_BT709.0 as u32)?;
        t.SetUINT32(&MF_MT_VIDEO_PRIMARIES, MFVideoPrimaries_BT709.0 as u32)?;
        t.SetUINT32(&MF_MT_TRANSFER_FUNCTION, MFVideoTransFunc_709.0 as u32)?;
        t.SetUINT32(&MF_MT_VIDEO_NOMINAL_RANGE, MFNominalRange_16_235.0 as u32)?;
        Ok(t)
    }
}

pub fn bytes_of(buffer: &IMFMediaBuffer) -> Result<Vec<u8>> {
    unsafe {
        let (mut data, mut len) = (std::ptr::null_mut(), 0);
        buffer.Lock(&mut data, None, Some(&mut len))?;
        let out = std::slice::from_raw_parts(data, len as usize).to_vec();
        buffer.Unlock()?;
        Ok(out)
    }
}

pub fn sample_of(data: &[u8], time: i64, duration: i64) -> Result<IMFSample> {
    unsafe {
        let buffer = MFCreateMemoryBuffer(data.len() as u32)?;
        let mut to = std::ptr::null_mut();
        buffer.Lock(&mut to, None, None)?;
        std::ptr::copy_nonoverlapping(data.as_ptr(), to, data.len());
        buffer.Unlock()?;
        buffer.SetCurrentLength(data.len() as u32)?;
        let sample = MFCreateSample()?;
        sample.AddBuffer(&buffer)?;
        sample.SetSampleTime(time)?;
        sample.SetSampleDuration(duration)?;
        Ok(sample)
    }
}

/// One picture or packet out of an encoder. None when it wants more input first, or will say when to ask again.
fn output(mft: &IMFTransform, minimum: u32, says_when: bool) -> Result<Option<IMFSample>> {
    loop {
        unsafe {
            let info = mft.GetOutputStreamInfo(0)?;
            let allocates = info.dwFlags & (MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0 | MFT_OUTPUT_STREAM_CAN_PROVIDE_SAMPLES.0) as u32 != 0;
            let own = if allocates {
                None
            } else {
                let s = MFCreateSample()?;
                s.AddBuffer(&MFCreateMemoryBuffer(info.cbSize.max(minimum))?)?;
                Some(s)
            };
            let mut buffer = [MFT_OUTPUT_DATA_BUFFER { pSample: ManuallyDrop::new(own), ..Default::default() }];
            let result = mft.ProcessOutput(0, &mut buffer, &mut 0);
            let sample = ManuallyDrop::take(&mut buffer[0].pSample);
            ManuallyDrop::drop(&mut buffer[0].pEvents);
            match result {
                Ok(()) => return Ok(sample),
                Err(e) if e.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => return Ok(None),
                Err(e) if e.code() == MF_E_TRANSFORM_STREAM_CHANGE => {
                    mft.SetOutputType(0, &mft.GetOutputAvailableType(0, 0)?, 0)?;
                    if says_when {
                        return Ok(None);
                    }
                }
                Err(e) => return Err(e.into()),
            }
        }
    }
}

struct State {
    waiting: VecDeque<(Shared<IMFSample>, bool)>,
    wanted: u32,
    last_key: i64,
    drained: bool,
    dropped: u64,
    problem: Option<String>,
}

struct Inner {
    gpu: Shared<Gpu>,
    mft: Shared<IMFTransform>,
    settings: Shared<ICodecAPI>,
    events: Option<Shared<IMFMediaEventGenerator>>,
    config: Arc<VideoConfig>,
    key: Arc<AtomicBool>,
    on_frame: Box<dyn Fn(Frame) + Send + Sync>,
    state: Mutex<State>,
    changed: Condvar,
    staging: Mutex<Option<Shared<ID3D11Texture2D>>>,
}

pub struct Encoder {
    inner: Arc<Inner>,
    activate: Shared<IMFActivate>,
    thread: Option<std::thread::JoinHandle<()>>,
    pub name: String,
    pub hardware: bool,
}

const KEYFRAME_SECONDS: i64 = 2;

fn set(settings: &ICodecAPI, key: &GUID, value: impl Into<VARIANT>) {
    // Not every graphics card has every setting. The encoder uses its own default for the ones it refuses.
    let _ = unsafe { settings.SetValue(key, &value.into()) };
}

fn kind(format: GUID) -> MFT_REGISTER_TYPE_INFO {
    MFT_REGISTER_TYPE_INFO { guidMajorType: MFMediaType_Video, guidSubtype: format }
}

fn format(codec: Codec) -> GUID {
    match codec {
        Codec::H264 => MFVideoFormat_H264,
        Codec::Hevc => MFVideoFormat_HEVC,
        Codec::Av1 => MFVideoFormat_AV1,
    }
}

fn candidates(codec: Codec, hardware: bool) -> Result<Vec<(IMFActivate, String)>> {
    let flags = if hardware { MFT_ENUM_FLAG_HARDWARE } else { MFT_ENUM_FLAG_SYNCMFT };
    list(MFT_CATEGORY_VIDEO_ENCODER, flags, kind(MFVideoFormat_NV12), Some(kind(format(codec))))
}

fn list(
    category: GUID,
    flags: MFT_ENUM_FLAG,
    input: MFT_REGISTER_TYPE_INFO,
    output: Option<MFT_REGISTER_TYPE_INFO>,
) -> Result<Vec<(IMFActivate, String)>> {
    unsafe {
        let (mut list, mut count) = (std::ptr::null_mut(), 0);
        let output = output.as_ref().map(|o| o as *const _);
        MFTEnumEx(category, flags | MFT_ENUM_FLAG_SORTANDFILTER, Some(&input), output, &mut list, &mut count)?;
        let mut found = Vec::new();
        for i in 0..count as usize {
            let Some(activate) = std::ptr::read(list.add(i)) else { continue };
            let (mut text, mut len) = (PWSTR::null(), 0);
            let mut name = String::from("unnamed encoder");
            if activate.GetAllocatedString(&MFT_FRIENDLY_NAME_Attribute, &mut text, &mut len).is_ok() {
                name = text.to_string().unwrap_or(name);
                CoTaskMemFree(Some(text.0 as _));
            }
            found.push((activate, name));
        }
        CoTaskMemFree(Some(list as _));
        Ok(found)
    }
}

/// The names of the graphics card's own encoders for this format.
pub fn hardware_names(codec: Codec) -> Vec<String> {
    candidates(codec, true).map(|l| l.into_iter().map(|c| c.1).collect()).unwrap_or_default()
}

/// The names of what can play this format.
pub fn decoder_names(codec: Codec) -> Vec<String> {
    let flags = MFT_ENUM_FLAG_SYNCMFT | MFT_ENUM_FLAG_ASYNCMFT | MFT_ENUM_FLAG_HARDWARE;
    let found = list(MFT_CATEGORY_VIDEO_DECODER, flags, kind(format(codec)), None);
    found.map(|l| l.into_iter().map(|c| c.1).collect()).unwrap_or_default()
}

impl Encoder {
    /// Set `key` to get a keyframe next.
    pub fn new(gpu: Gpu, config: Arc<VideoConfig>, bitrate: u32, effort: Effort, key: Arc<AtomicBool>, on_frame: impl Fn(Frame) + Send + Sync + 'static) -> Result<Self> {
        let mut problems = Vec::new();
        for hardware in [true, false] {
            // Windows only comes with a software encoder for H.264.
            if !hardware && config.codec != Codec::H264 {
                break;
            }
            for (activate, name) in candidates(config.codec, hardware)? {
                match Self::configure(&activate, &gpu, &config, bitrate, effort, hardware) {
                    Ok((mft, settings, events)) => {
                        return Self::start(gpu, config, key, Box::new(on_frame), activate, mft, settings, events, name, hardware);
                    }
                    Err(e) => {
                        let _ = unsafe { activate.ShutdownObject() };
                        problems.push(format!("{name}: {e:#}"));
                    }
                }
            }
        }
        if problems.is_empty() {
            bail!("This PC's graphics card can't record {}.", config.codec.name());
        }
        bail!("Couldn't start an encoder for {} ({}).", config.codec.name(), problems.join("; "))
    }

    fn configure(
        activate: &IMFActivate,
        gpu: &Gpu,
        c: &VideoConfig,
        bitrate: u32,
        effort: Effort,
        hardware: bool,
    ) -> Result<(IMFTransform, ICodecAPI, Option<IMFMediaEventGenerator>)> {
        unsafe {
            let mft: IMFTransform = activate.ActivateObject()?;
            let attributes = mft.GetAttributes().ok();
            let flag = |key| attributes.as_ref().and_then(|a| a.GetUINT32(key).ok()).unwrap_or(0) != 0;
            let is_async = flag(&MF_TRANSFORM_ASYNC);
            if let Some(a) = &attributes {
                if is_async {
                    a.SetUINT32(&MF_TRANSFORM_ASYNC_UNLOCK, 1)?;
                }
                let _ = a.SetUINT32(&MF_LOW_LATENCY, 1);
            }
            if hardware {
                ensure!(flag(&MF_SA_D3D11_AWARE), "it doesn't take frames from graphics memory");
                mft.ProcessMessage(MFT_MESSAGE_SET_D3D_MANAGER, gpu.manager.as_raw() as usize)?;
            }
            // Some drivers only take these before the formats are set.
            let settings: ICodecAPI = mft.cast()?;
            set(&settings, &CODECAPI_AVEncCommonRateControlMode, eAVEncCommonRateControlMode_PeakConstrainedVBR.0 as u32);
            set(&settings, &CODECAPI_AVEncCommonMeanBitRate, bitrate);
            set(&settings, &CODECAPI_AVEncCommonMaxBitRate, bitrate / 2 * 3);
            set(&settings, &CODECAPI_AVEncCommonQualityVsSpeed, match effort {
                Effort::Best => 100u32,
                Effort::Balanced => 50,
                Effort::Fastest => 0,
            });
            set(&settings, &CODECAPI_AVEncMPVGOPSize, c.fps * KEYFRAME_SECONDS as u32);
            // Without B-frames, pictures come out in the order they're shown, so clips can be cut without re-encoding.
            set(&settings, &CODECAPI_AVEncMPVDefaultBPictureCount, 0u32);
            set(&settings, &CODECAPI_AVLowLatencyMode, true);
            let profile = match c.codec {
                Codec::H264 => eAVEncH264VProfile_High.0,
                Codec::Hevc => eAVEncH265VProfile_Main_420_8.0,
                Codec::Av1 => eAVEncAV1VProfile_Main_420_8.0,
            };
            let out = video_type(&format(c.codec), c.width, c.height, c.fps)?;
            out.SetUINT32(&MF_MT_AVG_BITRATE, bitrate)?;
            out.SetUINT32(&MF_MT_MPEG2_PROFILE, profile as u32)?;
            mft.SetOutputType(0, &out, 0)?;
            mft.SetInputType(0, &video_type(&MFVideoFormat_NV12, c.width, c.height, c.fps)?, 0)?;
            let events = if is_async { Some(mft.cast()?) } else { None };
            Ok((mft, settings, events))
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn start(
        gpu: Gpu,
        config: Arc<VideoConfig>,
        key: Arc<AtomicBool>,
        on_frame: Box<dyn Fn(Frame) + Send + Sync>,
        activate: IMFActivate,
        mft: IMFTransform,
        settings: ICodecAPI,
        events: Option<IMFMediaEventGenerator>,
        name: String,
        hardware: bool,
    ) -> Result<Self> {
        unsafe {
            mft.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)?;
            mft.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)?;
        }
        let inner = Arc::new(Inner {
            gpu: Shared(gpu),
            mft: Shared(mft),
            settings: Shared(settings),
            events: events.map(Shared),
            config,
            key,
            on_frame,
            state: Mutex::new(State {
                waiting: VecDeque::new(),
                wanted: 0,
                last_key: i64::MIN / 2,
                drained: false,
                dropped: 0,
                problem: None,
            }),
            changed: Condvar::new(),
            staging: Mutex::new(None),
        });
        let thread = inner.events.is_some().then(|| {
            let inner = inner.clone();
            std::thread::spawn(move || inner.run())
        });
        Ok(Self { inner, activate: Shared(activate), thread, name, hardware })
    }

    pub fn encode(&self, sample: IMFSample, pts: i64) -> Result<()> {
        let i = &self.inner;
        unsafe {
            sample.SetSampleTime(pts)?;
            sample.SetSampleDuration(SECOND / i.config.fps as i64)?;
        }
        let mut s = i.state.lock().unwrap();
        if let Some(p) = &s.problem {
            bail!("{p}");
        }
        // Frames only come when the screen changes, so the encoder's own count of frames isn't enough for this.
        let key = i.key.swap(false, Relaxed) || pts - s.last_key >= KEYFRAME_SECONDS * SECOND;
        if key {
            s.last_key = pts;
        }
        if i.events.is_none() {
            return i.encode_now(sample, pts, key);
        }
        s.waiting.push_back((Shared(sample), key));
        // A game can keep the graphics card so busy that the encoder falls behind.
        while s.waiting.len() > 6 {
            let lost = s.waiting.pop_front().unwrap();
            if lost.1 {
                s.waiting[0].1 = true;
            }
            s.dropped += 1;
        }
        i.feed(&mut s);
        Ok(())
    }

    /// For pictures that come faster than they can be encoded and all have to be kept.
    pub fn wait_for_room(&self) -> Result<()> {
        let i = &self.inner;
        if i.events.is_some() {
            let (s, slow) = i.changed.wait_timeout_while(i.state.lock().unwrap(), Duration::from_secs(10), |s| s.waiting.len() > 3 && s.problem.is_none()).unwrap();
            if slow.timed_out() || s.problem.is_some() {
                bail!("{}", s.problem.as_deref().unwrap_or("The encoder stopped answering."));
            }
        }
        Ok(())
    }

    pub fn dropped(&self) -> u64 {
        self.inner.state.lock().unwrap().dropped
    }

}

impl Drop for Encoder {
    /// Lets the encoder finish what it was given, then stops it.
    fn drop(&mut self) {
        let i = &self.inner;
        if i.events.is_some() {
            let limit = Duration::from_millis(500);
            drop(i.changed.wait_timeout_while(i.state.lock().unwrap(), limit, |s| !s.waiting.is_empty() && s.problem.is_none()));
        }
        i.state.lock().unwrap().waiting.clear();
        unsafe {
            let _ = i.mft.ProcessMessage(MFT_MESSAGE_NOTIFY_END_OF_STREAM, 0);
            let _ = i.mft.ProcessMessage(MFT_MESSAGE_COMMAND_DRAIN, 0);
        }
        if i.events.is_some() {
            let limit = Duration::from_millis(1500);
            drop(i.changed.wait_timeout_while(i.state.lock().unwrap(), limit, |s| !s.drained && s.problem.is_none()));
        } else {
            let _ = i.collect();
        }
        unsafe {
            let _ = i.mft.ProcessMessage(MFT_MESSAGE_NOTIFY_END_STREAMING, 0);
            if self.hardware {
                // Lets go of the graphics card.
                let _ = i.mft.ProcessMessage(MFT_MESSAGE_SET_D3D_MANAGER, 0);
            }
            if let Ok(s) = i.mft.cast::<IMFShutdown>() {
                let _ = s.Shutdown();
            }
            // Windows keeps the encoder until it's told this too.
            let _ = self.activate.ShutdownObject();
        }
        if let Some(t) = self.thread.take() {
            // Some drivers don't end the wait for an event when they're shut down.
            for _ in 0..100 {
                if t.is_finished() {
                    let _ = t.join();
                    break;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
        }
    }
}

impl Inner {
    fn feed(&self, s: &mut State) {
        while s.wanted > 0 {
            let Some((sample, key)) = s.waiting.pop_front() else { break };
            if key {
                set(&self.settings, &CODECAPI_AVEncVideoForceKeyFrame, 1u32);
            }
            s.wanted -= 1;
            if let Err(e) = unsafe { self.mft.ProcessInput(0, &*sample, 0) } {
                s.problem = Some(format!("The encoder stopped: {e}"));
            }
        }
        self.changed.notify_all();
    }

    /// Hardware encoders say when they want a frame and when one is done.
    #[allow(non_upper_case_globals)]
    fn run(&self) {
        let events = self.events.as_ref().unwrap();
        loop {
            // Fails when the encoder is shut down.
            let Ok(event) = (unsafe { events.GetEvent(MF_EVENT_FLAG_NONE) }) else { return };
            let kind = unsafe { event.GetType() }.map(|t| MF_EVENT_TYPE(t as i32)).unwrap_or(MEUnknown);
            let result = match kind {
                METransformNeedInput => {
                    let mut s = self.state.lock().unwrap();
                    s.wanted += 1;
                    self.feed(&mut s);
                    Ok(())
                }
                METransformHaveOutput => {
                    let sample = {
                        let _input = self.state.lock().unwrap();
                        output(&self.mft, 0, true)
                    };
                    sample.and_then(|s| s.map_or(Ok(()), |s| self.deliver(&s)))
                }
                METransformDrainComplete => {
                    self.state.lock().unwrap().drained = true;
                    self.changed.notify_all();
                    return;
                }
                MEError => Err(anyhow!("{:?}", unsafe { event.GetStatus() })),
                _ => Ok(()),
            };
            if let Err(e) = result {
                self.state.lock().unwrap().problem = Some(format!("The encoder stopped: {e:#}"));
                self.changed.notify_all();
                return;
            }
        }
    }

    /// Windows' own encoder runs on the processor, so the frame leaves graphics memory first.
    fn encode_now(&self, sample: IMFSample, pts: i64, key: bool) -> Result<()> {
        let c = &self.config;
        let (texture, index) = texture_in(&sample)?;
        let mut staging = self.staging.lock().unwrap();
        if staging.is_none() {
            *staging = Some(Shared(self.gpu.texture(c.width, c.height, DXGI_FORMAT_NV12, true)?));
        }
        let data = self.gpu.read(&texture, index, staging.as_ref().unwrap())?;
        if key {
            set(&self.settings, &CODECAPI_AVEncVideoForceKeyFrame, 1u32);
        }
        let input = sample_of(&data, pts, SECOND / c.fps as i64)?;
        if let Err(e) = unsafe { self.mft.ProcessInput(0, &input, 0) } {
            ensure!(e.code() == MF_E_NOTACCEPTING, e);
            self.collect()?;
            unsafe { self.mft.ProcessInput(0, &input, 0)? };
        }
        self.collect()
    }

    fn collect(&self) -> Result<()> {
        while let Some(s) = output(&self.mft, self.config.width * self.config.height * 3 / 2, false)? {
            self.deliver(&s)?;
        }
        Ok(())
    }

    fn deliver(&self, sample: &IMFSample) -> Result<()> {
        let raw = bytes_of(&unsafe { sample.ConvertToContiguousBuffer()? })?;
        let pts = unsafe { sample.GetSampleTime()? };
        let (data, key) = to_mp4(&raw, self.config.codec, &mut self.config.params.lock().unwrap());
        if !self.config.ready() {
            // Some encoders only give these separately.
            let blob = unsafe {
                let t = self.mft.GetOutputCurrentType(0)?;
                let mut b = vec![0; t.GetBlobSize(&MF_MT_MPEG_SEQUENCE_HEADER).unwrap_or(0) as usize];
                if !b.is_empty() {
                    t.GetBlob(&MF_MT_MPEG_SEQUENCE_HEADER, &mut b, None)?;
                }
                b
            };
            to_mp4(&blob, self.config.codec, &mut self.config.params.lock().unwrap() as &mut Params);
        }
        if self.config.ready() && !data.is_empty() {
            (self.on_frame)(Frame { pts, key, data, config: self.config.clone() });
        }
        Ok(())
    }
}

pub struct Aac {
    mft: IMFTransform,
    fed: i64,
}

impl Aac {
    pub fn new() -> Result<Self> {
        unsafe {
            let mft: IMFTransform = windows::Win32::System::Com::CoCreateInstance(
                &AACMFTEncoder,
                None,
                windows::Win32::System::Com::CLSCTX_INPROC_SERVER,
            )?;
            let kind = |format: &GUID, bytes: u32| -> Result<IMFMediaType> {
                let t = MFCreateMediaType()?;
                t.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Audio)?;
                t.SetGUID(&MF_MT_SUBTYPE, format)?;
                t.SetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE, 16)?;
                t.SetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND, RATE as u32)?;
                t.SetUINT32(&MF_MT_AUDIO_NUM_CHANNELS, 2)?;
                t.SetUINT32(&MF_MT_AUDIO_AVG_BYTES_PER_SECOND, bytes)?;
                Ok(t)
            };
            let input = kind(&MFAudioFormat_PCM, RATE as u32 * 4)?;
            input.SetUINT32(&MF_MT_AUDIO_BLOCK_ALIGNMENT, 4)?;
            mft.SetInputType(0, &input, 0)?;
            let out = kind(&MFAudioFormat_AAC, crate::media::AAC_BITRATE / 8)?;
            out.SetUINT32(&MF_MT_AAC_PAYLOAD_TYPE, 0)?;
            out.SetUINT32(&MF_MT_AAC_AUDIO_PROFILE_LEVEL_INDICATION, 0x29)?;
            mft.SetOutputType(0, &out, 0)?;
            mft.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)?;
            mft.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)?;
            Ok(Self { mft, fed: 0 })
        }
    }

    pub fn encode(&mut self, samples: &[f32]) -> Result<Vec<Vec<u8>>> {
        let mut packets = Vec::new();
        // An eighth of a second at a time, so a long silence isn't one huge buffer.
        for part in samples.chunks(1024 * 2 * 6) {
            let pcm: Vec<u8> = part.iter().flat_map(|s| ((s * 32767.0).round() as i16).to_le_bytes()).collect();
            let frames = part.len() as i64 / 2;
            let sample = sample_of(&pcm, self.fed * SECOND / RATE, frames * SECOND / RATE)?;
            self.fed += frames;
            unsafe { self.mft.ProcessInput(0, &sample, 0)? };
            while let Some(s) = output(&self.mft, 8192, false)? {
                packets.push(bytes_of(&unsafe { s.ConvertToContiguousBuffer()? })?);
            }
        }
        packets.retain(|p| !p.is_empty());
        Ok(packets)
    }
}
