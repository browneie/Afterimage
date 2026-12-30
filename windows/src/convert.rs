use crate::{
    encoder::{Aac, Encoder, start_media_foundation},
    gpu::{Converter, Gpu, texture_in},
    inputs::{self, KEYS, Place, Track},
    logic::{Export, Format, GIF_SECONDS, soft_limit, target_bitrate, uhd_size},
    media::{AAC_FRAME, Codec, RATE, SECOND, VideoConfig},
    settings::Effort,
    mp4::{Clip, Remade, VIDEO_SCALE, Writer},
};
use anyhow::{Context, Result, bail, ensure};
use std::{
    collections::{HashMap, hash_map::Entry},
    path::Path,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering::Relaxed},
    },
    time::{Duration, Instant},
};
use windows::{
    Win32::{Graphics::{Direct3D11::{D3D11_BOX, ID3D11Texture2D}, Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM}, Media::MediaFoundation::*, System::Com::StructuredStorage::PROPVARIANT},
    core::{GUID, HSTRING, Interface},
};

/// Saves a part of a clip as a new file and gives its length. `progress` goes from 0 to 1. Nothing is left behind when it's stopped or fails.
pub fn export(source: &Path, from: f64, to: f64, how: &Export, path: &Path, progress: impl Fn(f64) + Sync, stop: &AtomicBool) -> Result<f64> {
    let clip = Clip::open(source)?;
    let to = to.min(clip.seconds());
    ensure!(from < to, "The part to keep is empty.");
    ensure!(how.format != Format::Gif || to - from <= GIF_SECONDS + 0.05, "A GIF can be up to {GIF_SECONDS:.0} seconds. Drag the handles closer together.");
    // What the original takes, which converting goes by.
    let (bits, codec) = (std::fs::metadata(source)?.len() as f64 * 8.0 / clip.seconds(), clip.config().codec);
    drop(clip);
    let held = || crate::clips::note(source, crate::clips::INPUTS).and_then(|t| Track::parse(&t))?.part((from * 1000.0) as i64, (to * 1000.0) as i64);
    let keys = how.draws().and_then(|place| Some((held()?, place)));
    let Some(preset) = how.blurs() else { return convert(source, from, to, how, bits, codec, false, keys, path, progress, stop) };
    let keys = keys.map(|(t, place)| (t.paced(preset.speed()), place));
    let tools = crate::system::blur().context("f0e blur isn't installed. Get it in Settings, Add-ons.")?;
    let blurred = crate::blur::render(&tools, source, from, to, &how.sounds.iter().map(|v| if *v > 0 { 100 } else { 0 }).collect::<Vec<_>>(), preset, |p| progress(p * 0.9), stop)?;
    let length = Clip::open(&blurred.clip)?.seconds();
    let how = Export { sounds: how.sounds.iter().copied().filter(|v| *v > 0).collect(), blur: None, ..how.clone() };
    convert(&blurred.clip, 0.0, length, &how, bits, codec, true, keys, path, |p| progress(0.9 + p * 0.1), stop)
}

/// `bits`: how many each second of the original takes, in `codec`. `again`: encode in any case, because `source` only has large files' quality.
#[allow(clippy::too_many_arguments)]
fn convert(source: &Path, from: f64, to: f64, how: &Export, mut bits: f64, codec: Codec, again: bool, keys: Option<(Track, Place)>, path: &Path, progress: impl Fn(f64), stop: &AtomicBool) -> Result<f64> {
    let mut clip = Clip::open(source)?;
    let (width, height, fps) = (clip.config().width, clip.config().height, clip.config().fps);
    let wanted = match how.format {
        Format::Gif => return whole(path, |part| gif(source, from, to, (width, height), part, &progress, stop)),
        Format::Mp3 => return whole(path, |part| mp3(source, from, to, &chosen(&clip, how), part, &progress, stop)),
        Format::Original => codec,
        Format::H264 => Codec::H264,
        Format::Hevc | Format::Uhd => Codec::Hevc,
    };
    let louder = |track, percent, from, to| louder(source, track, percent, from, to, stop);
    let quality = if how.format == Format::Original { 100 } else { how.quality };
    let large = how.format == Format::Uhd;
    if !again && !large && keys.is_none() && quality >= 100 && codec == wanted {
        return clip.save_with(None, from, to, &how.sounds, path, louder);
    }
    let (w, h) = if large { uhd_size(width, height).context("This clip is already 4K or larger.")? } else { (width, height) };
    if large {
        bits *= (w as f64 * h as f64) / (width as f64 * height as f64);
    }
    let picture = path.with_extension("picture");
    let made = encode(source, from, to, VideoConfig::new(wanted, w, h, fps), target_bitrate(bits, codec, wanted, quality), keys, &picture, &progress, stop);
    let made = made.and_then(|()| clip.save_with(Some(&mut Clip::open(&picture)?), from, to, &how.sounds, path, louder));
    for left in [picture.clone(), crate::mp4::part(&picture)] {
        if left.exists() {
            let _ = std::fs::remove_file(left);
        }
    }
    made
}

/// Which sound tracks to keep, by number, and how loud.
fn chosen(clip: &Clip, how: &Export) -> Vec<(usize, u32)> {
    (0..clip.sounds().len()).map(|i| (i, how.sounds.get(i).copied().unwrap_or(100))).filter(|s| s.1 > 0).collect()
}

/// Encodes a part of a sound track again at another volume.
fn louder(source: &Path, track: usize, percent: u32, from: f64, to: f64, stop: &AtomicBool) -> Result<Remade> {
    let skip = encoder_delay()?;
    let mut sound = Sound::open(source, track, percent, from)?;
    let mut encoder = Aac::new()?;
    let count = (((to - from) * RATE as f64) as i64 + skip) as usize / AAC_FRAME as usize + 1;
    let mut packets = Vec::with_capacity(count);
    // The encoder keeps a little to itself, which the silence after the end pushes out.
    while packets.len() < count {
        ensure!(!stop.load(Relaxed), "Stopped");
        let mut samples = vec![0.0; RATE as usize / 5 * 2];
        sound.mix(&mut samples)?;
        samples.iter_mut().for_each(|s| *s = soft_limit(*s));
        packets.extend(encoder.encode(&samples)?);
    }
    packets.truncate(count);
    Ok(Remade { packets, skip })
}

/// How many samples later a sound comes out of Windows' encoder and decoder than it went in.
pub fn encoder_delay() -> Result<i64> {
    static DELAY: std::sync::OnceLock<i64> = std::sync::OnceLock::new();
    if let Some(d) = DELAY.get() {
        return Ok(*d);
    }
    start_media_foundation()?;
    const CLICK: usize = 20_000;
    let mut samples = vec![0.0; RATE as usize * 2 * 2];
    samples[CLICK * 2..CLICK * 2 + 2].fill(0.9);
    let path = std::env::temp_dir().join(format!("Afterimage-click-{}-{:?}.mp4", std::process::id(), std::thread::current().id()));
    let heard = (|| {
        let mut writer = Writer::create(&path)?;
        let track = writer.add_sound("", Default::default());
        for (i, p) in (0..).zip(Aac::new()?.encode(&samples)?) {
            writer.write(track, &p, i * AAC_FRAME, true)?;
        }
        writer.finish()?;
        let mut heard = vec![0.0; RATE as usize * 2];
        Sound::open(&path, 0, 100, 0.0)?.mix(&mut heard)?;
        anyhow::Ok(heard)
    })();
    let _ = std::fs::remove_file(&path);
    let heard = heard?;
    let loudest = (0..heard.len()).step_by(2).max_by(|a, b| heard[*a].abs().total_cmp(&heard[*b].abs())).unwrap_or(0);
    let delay = loudest as i64 / 2 - CLICK as i64;
    ensure!((0..RATE / 4).contains(&delay), "Windows' sound encoder moves the sound by {delay} samples.");
    Ok(*DELAY.get_or_init(|| delay))
}

/// Gives the file its name once it's whole.
fn whole(path: &Path, make: impl FnOnce(&Path) -> Result<f64>) -> Result<f64> {
    let part = crate::mp4::part(path);
    let made = make(&part).and_then(|length| Ok(std::fs::rename(&part, path).map(|()| length)?));
    if made.is_err() {
        let _ = std::fs::remove_file(&part);
    }
    made
}

/// Widest a GIF gets, and how many hundredths of a second each of its pictures lasts.
const GIF_WIDTH: u32 = 480;
const GIF_STEP: f64 = 7.0;

fn gif(source: &Path, from: f64, to: f64, size: (u32, u32), path: &Path, progress: &impl Fn(f64), stop: &AtomicBool) -> Result<f64> {
    start_media_foundation()?;
    let scale = (GIF_WIDTH as f64 / size.0 as f64).min(1.0);
    let even = |v: u32| ((v as f64 * scale / 2.0).round() as u32 * 2).max(16);
    let (w, h) = (even(size.0), even(size.1));
    let (video, row) = (MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32, w as usize * 4);
    let (reader, upside_down) = unsafe {
        let mut attributes = None;
        MFCreateAttributes(&mut attributes, 1)?;
        let attributes = attributes.unwrap();
        attributes.SetUINT32(&MF_SOURCE_READER_ENABLE_ADVANCED_VIDEO_PROCESSING, 1)?;
        let reader = MFCreateSourceReaderFromURL(&HSTRING::from(source), &attributes).context("Couldn't open the clip")?;
        reader.SetStreamSelection(MF_SOURCE_READER_ALL_STREAMS.0 as u32, false)?;
        reader.SetStreamSelection(video, true)?;
        let kind = MFCreateMediaType()?;
        kind.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
        kind.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_RGB32)?;
        kind.SetUINT64(&MF_MT_FRAME_SIZE, (w as u64) << 32 | h as u64)?;
        kind.SetUINT32(&MF_MT_DEFAULT_STRIDE, row as u32)?;
        reader.SetCurrentMediaType(video, None, &kind).context("This PC can't decode the clip")?;
        let stride = reader.GetCurrentMediaType(video)?.GetUINT32(&MF_MT_DEFAULT_STRIDE).unwrap_or(row as u32) as i32;
        reader.SetCurrentPosition(&GUID::zeroed(), &PROPVARIANT::from((from * SECOND as f64) as i64))?;
        (reader, stride < 0)
    };
    let mut gif = image::codecs::gif::GifEncoder::new_with_speed(std::io::BufWriter::new(std::fs::File::create(path)?), 10);
    gif.set_repeat(image::codecs::gif::Repeat::Infinite)?;
    let count = ((to - from) * 100.0 / GIF_STEP).round().max(1.0) as u32;
    let mut done = 0;
    // The picture that's shown, and since when.
    let mut now: Option<Vec<u8>> = None;
    loop {
        ensure!(!stop.load(Relaxed), "Stopped");
        let (mut flags, mut time, mut sample) = (0, 0, None);
        unsafe { reader.ReadSample(video, 0, None, Some(&mut flags), Some(&mut time), Some(&mut sample)) }.context("Couldn't read the clip")?;
        ensure!(flags & MF_SOURCE_READERF_ERROR.0 as u32 == 0, "Couldn't read the clip");
        let end = flags & MF_SOURCE_READERF_ENDOFSTREAM.0 as u32 != 0;
        let at = time as f64 / SECOND as f64 - from;
        // Clips only have pictures when something moved: each lasts until the next.
        let until = if end { count } else { ((at * 100.0 / GIF_STEP - 0.01).ceil().max(0.0) as u32).min(count) };
        if until > done
            && let Some(pixels) = now.take()
        {
            let picture = image::RgbaImage::from_raw(w, h, pixels).context("Windows gave an odd picture")?;
            let delay = image::Delay::from_numer_denom_ms((until - done) * GIF_STEP as u32 * 10, 1);
            gif.encode_frame(image::Frame::from_parts(picture, 0, 0, delay))?;
            done = until;
            progress(done as f64 / count as f64);
        }
        if done >= count || end {
            break;
        }
        let Some(sample) = sample else { continue };
        let mut pixels = crate::encoder::bytes_of(&unsafe { sample.ConvertToContiguousBuffer()? })?;
        ensure!(pixels.len() >= row * h as usize, "Windows gave an odd picture");
        pixels.truncate(row * h as usize);
        if upside_down {
            pixels = pixels.rchunks(row).flatten().copied().collect();
        }
        for p in pixels.as_chunks_mut::<4>().0 {
            *p = [p[2], p[1], p[0], 255];
        }
        now = Some(pixels);
    }
    ensure!(done > 0, "There's no picture in that part.");
    drop(gif);
    Ok(done as f64 * GIF_STEP / 100.0)
}

/// One sound track, read as it's needed.
struct Sound {
    reader: IMFSourceReader,
    stream: u32,
    volume: f32,
    /// What's read and not used yet, and how many samples in the track come before it.
    ready: std::collections::VecDeque<f32>,
    position: i64,
    ended: bool,
}

impl Sound {
    fn open(source: &Path, track: usize, percent: u32, from: f64) -> Result<Self> {
        unsafe {
            let reader = MFCreateSourceReaderFromURL(&HSTRING::from(source), None).context("Couldn't open the clip")?;
            let is_sound = |i: &u32| reader.GetNativeMediaType(*i, 0).and_then(|t| t.GetGUID(&MF_MT_MAJOR_TYPE)).is_ok_and(|k| k == MFMediaType_Audio);
            let stream = (0..16).filter(is_sound).nth(track).context("The clip has no sound.")?;
            reader.SetStreamSelection(MF_SOURCE_READER_ALL_STREAMS.0 as u32, false)?;
            reader.SetStreamSelection(stream, true)?;
            let kind = MFCreateMediaType()?;
            kind.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Audio)?;
            kind.SetGUID(&MF_MT_SUBTYPE, &MFAudioFormat_Float)?;
            reader.SetCurrentMediaType(stream, None, &kind).context("This PC can't decode the clip's sound")?;
            reader.SetCurrentPosition(&GUID::zeroed(), &PROPVARIANT::from((from * SECOND as f64) as i64))?;
            Ok(Self { reader, stream, volume: percent as f32 / 100.0, ready: Default::default(), position: (from * RATE as f64) as i64 * 2, ended: false })
        }
    }

    /// Adds the next samples to `to`. Silence once the track has ended.
    fn mix(&mut self, to: &mut [f32]) -> Result<()> {
        while self.ready.len() < to.len() && !self.ended {
            let (mut flags, mut time, mut sample) = (0, 0, None);
            unsafe { self.reader.ReadSample(self.stream, 0, None, Some(&mut flags), Some(&mut time), Some(&mut sample)) }.context("Couldn't read the sound")?;
            ensure!(flags & MF_SOURCE_READERF_ERROR.0 as u32 == 0, "Couldn't read the sound");
            self.ended = flags & MF_SOURCE_READERF_ENDOFSTREAM.0 as u32 != 0;
            let Some(sample) = sample else { continue };
            let data = crate::encoder::bytes_of(&unsafe { sample.ConvertToContiguousBuffer()? })?;
            let samples = data.as_chunks::<4>().0.iter().map(|b| f32::from_le_bytes(*b));
            // Where the next one belongs, against where this piece begins.
            let next = self.position + self.ready.len() as i64;
            let begins = (time as f64 * RATE as f64 / SECOND as f64).round() as i64 * 2;
            // Rounding the time moves it by a sample or two, which isn't a gap.
            let gap = if (begins - next).abs() <= 8 { 0 } else { begins - next };
            self.ready.extend(std::iter::repeat_n(0.0, gap.clamp(0, RATE * 60) as usize));
            self.ready.extend(samples.skip((-gap).max(0) as usize));
        }
        for t in to.iter_mut() {
            *t += self.ready.pop_front().unwrap_or(0.0) * self.volume;
        }
        self.position += to.len() as i64;
        Ok(())
    }
}

fn mp3(source: &Path, from: f64, to: f64, tracks: &[(usize, u32)], path: &Path, progress: &impl Fn(f64), stop: &AtomicBool) -> Result<f64> {
    ensure!(!tracks.is_empty(), "Pick a sound to save first.");
    start_media_foundation()?;
    let mut sounds = tracks.iter().map(|(t, percent)| Sound::open(source, *t, *percent, from)).collect::<Result<Vec<_>>>()?;
    unsafe {
        let mut attributes = None;
        MFCreateAttributes(&mut attributes, 1)?;
        let attributes = attributes.unwrap();
        attributes.SetGUID(&MF_TRANSCODE_CONTAINERTYPE, &MFTranscodeContainerType_MP3)?;
        let writer = MFCreateSinkWriterFromURL(&HSTRING::from(path), None, &attributes)?;
        let offered = MFTranscodeGetAudioOutputAvailableTypes(&MFAudioFormat_MP3, MFT_ENUM_FLAG_ALL.0 as u32, None).context("This PC has no MP3 encoder")?;
        let types = (0..offered.GetElementCount()?).filter_map(|i| offered.GetElement(i).ok()?.cast::<IMFMediaType>().ok());
        let fits = types.filter(|t| t.GetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND) == Ok(RATE as u32) && t.GetUINT32(&MF_MT_AUDIO_NUM_CHANNELS) == Ok(2));
        let best = fits.max_by_key(|t| t.GetUINT32(&MF_MT_AUDIO_AVG_BYTES_PER_SECOND).unwrap_or(0)).context("This PC has no MP3 encoder")?;
        let stream = writer.AddStream(&best)?;
        let input = MFCreateMediaType()?;
        input.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Audio)?;
        input.SetGUID(&MF_MT_SUBTYPE, &MFAudioFormat_PCM)?;
        for (key, value) in [
            (MF_MT_AUDIO_BITS_PER_SAMPLE, 16),
            (MF_MT_AUDIO_SAMPLES_PER_SECOND, RATE as u32),
            (MF_MT_AUDIO_NUM_CHANNELS, 2),
            (MF_MT_AUDIO_BLOCK_ALIGNMENT, 4),
            (MF_MT_AUDIO_AVG_BYTES_PER_SECOND, RATE as u32 * 4),
        ] {
            input.SetUINT32(&key, value)?;
        }
        writer.SetInputMediaType(stream, &input, None)?;
        writer.BeginWriting()?;
        let total = ((to - from) * RATE as f64) as i64;
        let mut done = 0;
        while done < total {
            ensure!(!stop.load(Relaxed), "Stopped");
            let frames = (total - done).min(RATE / 5);
            let mut mixed = vec![0.0; frames as usize * 2];
            for s in &mut sounds {
                s.mix(&mut mixed)?;
            }
            let pcm: Vec<u8> = mixed.iter().flat_map(|s| ((soft_limit(*s) * 32767.0).round() as i16).to_le_bytes()).collect();
            let sample = crate::encoder::sample_of(&pcm, done * SECOND / RATE, frames * SECOND / RATE)?;
            writer.WriteSample(stream, &sample)?;
            done += frames;
            progress(done as f64 / total as f64);
        }
        writer.Finalize().context("Couldn't finish the MP3")?;
    }
    Ok(to - from)
}

/// Draws the held keys on pictures.
struct Painter {
    boxes: [(u32, u32, u32, u32); KEYS.len()],
    /// Each key as it looks when it isn't held and when it is.
    drawn: HashMap<(usize, bool), Vec<u8>>,
}

impl Painter {
    fn new(place: Place, (width, height): (u32, u32)) -> Self {
        Self { boxes: inputs::boxes(place, width, height), drawn: HashMap::new() }
    }

    fn paint(&mut self, gpu: &Gpu, on: &ID3D11Texture2D, held: u32) -> Result<()> {
        for (i, (bit, label, ..)) in KEYS.iter().enumerate() {
            let ((x, y, w, h), down) = (self.boxes[i], held & bit != 0);
            let pixels = match self.drawn.entry((i, down)) {
                Entry::Occupied(e) => e.into_mut(),
                Entry::Vacant(e) => e.insert(inputs::draw(label, w, h, down)?),
            };
            let area = D3D11_BOX { left: x, top: y, front: 0, right: x + w, bottom: y + h, back: 1 };
            unsafe { gpu.context.UpdateSubresource(on, 0, Some(&area), pixels.as_ptr() as _, w * 4, 0) };
        }
        Ok(())
    }
}

/// Encodes the pictures between two moments again, into a file without sound.
#[allow(clippy::too_many_arguments)]
fn encode(source: &Path, from: f64, to: f64, config: Arc<VideoConfig>, bitrate: u32, keys: Option<(Track, Place)>, path: &Path, progress: &impl Fn(f64), stop: &AtomicBool) -> Result<()> {
    start_media_foundation()?;
    let gpu = Gpu::new()?;
    let reader = open(&gpu, source)?;
    let video = MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32;
    let ticks = |s: f64| (s * SECOND as f64) as i64;
    unsafe { reader.SetCurrentPosition(&GUID::zeroed(), &PROPVARIANT::from(ticks(from)))? };

    let mut writer = Writer::create(path)?;
    let track = writer.add_video(&config);
    let out = Arc::new(Mutex::new((writer, None::<anyhow::Error>)));
    let sink = out.clone();
    let mut converter = Converter::new(&gpu, config.width, config.height, config.fps)?;
    let encoder = Encoder::new(gpu.clone(), config.clone(), bitrate, Effort::Best, Arc::default(), move |f| {
        let mut o = sink.lock().unwrap();
        if let Err(e) = o.0.write(track, &f.data, f.pts * VIDEO_SCALE / SECOND, f.key) {
            o.1.get_or_insert(e);
        }
    })?;
    let mut copy = None;
    let mut painter = None;
    let mut first = None;
    loop {
        ensure!(!stop.load(Relaxed), "Stopped");
        if let Some(e) = out.lock().unwrap().1.take() {
            return Err(e.context("Couldn't write the new clip"));
        }
        let (mut flags, mut time, mut sample) = (0, 0, None);
        unsafe { reader.ReadSample(video, 0, None, Some(&mut flags), Some(&mut time), Some(&mut sample)) }.context("Couldn't read the clip")?;
        ensure!(flags & MF_SOURCE_READERF_ERROR.0 as u32 == 0, "Couldn't read the clip");
        if flags & MF_SOURCE_READERF_ENDOFSTREAM.0 as u32 != 0 || time >= ticks(to) {
            break;
        }
        // Reading starts at the keyframe before the part.
        let Some(sample) = sample.filter(|_| time + SECOND / 1000 >= ticks(from)) else { continue };
        let start = *first.get_or_insert(time);
        let (texture, index) = texture_in(&sample)?;
        let size = crate::gpu::size_of(&texture);
        // The reader's textures can be one of several in an array, which the converter doesn't take.
        if copy.as_ref().is_none_or(|(_, s)| *s != size) {
            copy = Some((gpu.texture(size.0, size.1, DXGI_FORMAT_B8G8R8A8_UNORM, false)?, size));
        }
        let mine = &copy.as_ref().unwrap().0;
        unsafe { gpu.context.CopySubresourceRegion(mine, 0, 0, 0, 0, &texture, index, None) };
        if let Some((track, place)) = &keys {
            painter.get_or_insert_with(|| Painter::new(*place, shown(&reader, video))).paint(&gpu, mine, track.at(((time - ticks(from)) / (SECOND / 1000)).max(0)))?;
        }
        encoder.wait_for_room()?;
        let waiting = Instant::now();
        let frame = loop {
            match converter.convert(mine, (size.0.min(shown(&reader, video).0), size.1.min(shown(&reader, video).1)))? {
                Some(f) => break f,
                None if waiting.elapsed() > Duration::from_secs(5) => bail!("The encoder stopped taking pictures."),
                None => std::thread::sleep(Duration::from_millis(1)),
            }
        };
        encoder.encode(frame, time - start)?;
        progress(((time - ticks(from)) as f64 / ticks(to - from) as f64).clamp(0.0, 1.0));
    }
    ensure!(first.is_some(), "There's no picture in that part.");
    let dropped = encoder.dropped();
    // This waits for the last pictures.
    drop(encoder);
    ensure!(dropped == 0, "The encoder lost {dropped} pictures.");
    let Ok(out) = Arc::try_unwrap(out) else { bail!("The encoder didn't stop.") };
    let (writer, problem) = out.into_inner().unwrap();
    match problem {
        Some(e) => Err(e.context("Couldn't write the new clip")),
        None => writer.finish(),
    }
}

/// The picture's own size, without the rows some decoders add.
fn shown(reader: &IMFSourceReader, stream: u32) -> (u32, u32) {
    let size = unsafe { reader.GetCurrentMediaType(stream).and_then(|t| t.GetUINT64(&MF_MT_FRAME_SIZE)) }.unwrap_or(u64::MAX);
    ((size >> 32) as u32, size as u32)
}

/// Gives a clip's pictures as BGRA textures.
fn open(gpu: &Gpu, source: &Path) -> Result<IMFSourceReader> {
    unsafe {
        let mut attributes = None;
        MFCreateAttributes(&mut attributes, 3)?;
        let attributes = attributes.unwrap();
        attributes.SetUnknown(&MF_SOURCE_READER_D3D_MANAGER, &gpu.manager)?;
        attributes.SetUINT32(&MF_READWRITE_ENABLE_HARDWARE_TRANSFORMS, 1)?;
        attributes.SetUINT32(&MF_SOURCE_READER_ENABLE_ADVANCED_VIDEO_PROCESSING, 1)?;
        let reader = MFCreateSourceReaderFromURL(&HSTRING::from(source), &attributes).context("Couldn't open the clip")?;
        reader.SetStreamSelection(MF_SOURCE_READER_ALL_STREAMS.0 as u32, false)?;
        let video = MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32;
        reader.SetStreamSelection(video, true)?;
        let kind = MFCreateMediaType()?;
        kind.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
        kind.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_ARGB32)?;
        reader.SetCurrentMediaType(video, None, &kind).context("This PC can't decode the clip")?;
        Ok(reader)
    }
}
