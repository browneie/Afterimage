use crate::media::{AAC_BITRATE, AAC_CONFIG, AAC_FRAME, CHANNELS, Codec, Params, RATE, VideoConfig, unescape};
use anyhow::{Context, Result, bail, ensure};
use std::{
    fs::File,
    io::{BufWriter, Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
    sync::Arc,
};

pub const VIDEO_SCALE: i64 = 90_000;
const MDAT_HEADER: u64 = 16;

/// In samples: what players skip at the start of a sound track, or how long they wait before it.
#[derive(Clone, Copy, Default)]
pub struct Sound {
    pub skip: i64,
    pub delay: i64,
}

enum Kind {
    Video(Arc<VideoConfig>),
    Sound(String, Sound),
}

struct Track {
    kind: Kind,
    scale: i64,
    last_duration: i64,
    /// Offset in the file, size, time to decode it, keyframe, how much later it's shown (earlier when negative).
    samples: Vec<(u64, u32, i64, bool, i64)>,
}

impl Track {
    /// When its frames are shown, in that order.
    fn shown(&self) -> Vec<i64> {
        let mut all: Vec<i64> = self.samples.iter().map(|s| s.2 + s.4).collect();
        all.sort();
        all
    }

    fn duration(&self) -> i64 {
        let shown = || self.samples.iter().map(|s| s.2 + s.4);
        shown().max().zip(shown().min()).map_or(0, |(last, first)| last - first + self.last_duration)
    }
}

/// Writes an MP4. The file appears under its name when it's finished, so a crash never leaves a broken clip there.
pub struct Writer {
    path: PathBuf,
    part: PathBuf,
    file: BufWriter<File>,
    tracks: Vec<Track>,
    mdat: u64,
    position: u64,
}

/// What a file is called until it's whole.
pub fn part(path: &Path) -> PathBuf {
    let mut part = path.as_os_str().to_owned();
    part.push(".part");
    part.into()
}

impl Writer {
    pub fn create(path: &Path) -> Result<Self> {
        let part = part(path);
        let mut file = BufWriter::with_capacity(1 << 20, File::create(&part).with_context(|| format!("Couldn't create {}", part.display()))?);
        let mut b = Boxes::default();
        b.nest(b"ftyp", |b| b.bytes(b"isom").u32(0x200).bytes(b"isomiso2avc1mp41"));
        file.write_all(&b.0)?;
        file.write_all(&mdat_header(0))?;
        let mdat = b.0.len() as u64;
        Ok(Self { path: path.into(), part, file, tracks: Vec::new(), mdat, position: mdat + MDAT_HEADER })
    }

    fn add(&mut self, kind: Kind, scale: i64, last_duration: i64) -> usize {
        self.tracks.push(Track { kind, scale, last_duration, samples: Vec::new() });
        self.tracks.len() - 1
    }

    pub fn add_video(&mut self, config: &Arc<VideoConfig>) -> usize {
        self.add(Kind::Video(config.clone()), VIDEO_SCALE, VIDEO_SCALE / config.fps.max(1) as i64)
    }

    pub fn add_sound(&mut self, name: &str, sound: Sound) -> usize {
        self.add(Kind::Sound(name.into(), sound), RATE, AAC_FRAME)
    }

    pub fn write(&mut self, track: usize, data: &[u8], time: i64, key: bool) -> Result<()> {
        self.write_late(track, data, time, 0, key)
    }

    /// `late`: how long after `time` the frame is shown, for frames that aren't stored in the order they're shown.
    pub fn write_late(&mut self, track: usize, data: &[u8], time: i64, late: i64, key: bool) -> Result<()> {
        let t = &mut self.tracks[track];
        // Two samples at the same moment would give one of them no length.
        let time = t.samples.last().map_or(time, |s| time.max(s.2 + 1));
        t.samples.push((self.position, data.len() as u32, time, key, late));
        self.file.write_all(data)?;
        self.position += data.len() as u64;
        Ok(())
    }

    pub fn finish(mut self) -> Result<()> {
        self.tracks.retain(|t| !t.samples.is_empty());
        let moov = self.moov();
        self.file.write_all(&moov)?;
        self.file.seek(SeekFrom::Start(self.mdat))?;
        self.file.write_all(&mdat_header(self.position - self.mdat))?;
        self.file.flush()?;
        self.file.get_ref().sync_all()?;
        let Writer { path, part, file, .. } = self;
        drop(file);
        std::fs::rename(&part, &path).with_context(|| format!("Couldn't save {}", path.display()))
    }

    fn moov(&self) -> Vec<u8> {
        let movie = |t: &Track| {
            let length = match &t.kind {
                Kind::Video(_) => t.duration(),
                Kind::Sound(_, s) => (t.duration() - s.skip).max(0) + s.delay,
            };
            length * 1000 / t.scale
        };
        let mut b = Boxes::default();
        b.nest(b"moov", |b| {
            b.full(b"mvhd", 0, 0, |b| {
                b.u32(0).u32(0).u32(1000).u32(self.tracks.iter().map(movie).max().unwrap_or(0) as u32);
                b.u32(0x10000).u16(0x100).zeros(10).matrix().zeros(24).u32(self.tracks.len() as u32 + 1)
            });
            let first_sound = self.tracks.iter().position(|t| matches!(t.kind, Kind::Sound(..)));
            for (i, t) in self.tracks.iter().enumerate() {
                let video = matches!(t.kind, Kind::Video(_));
                t.write(b, i as u32 + 1, video || Some(i) == first_sound, movie(t) as u32);
            }
            b
        });
        b.0
    }
}

fn mdat_header(size: u64) -> Vec<u8> {
    let mut b = Boxes::default();
    b.u32(1).bytes(b"mdat").u64(size);
    b.0
}

impl Track {
    /// How much before its decoding time the earliest frame would be shown. Players skip that much, as files can't say it.
    fn early(&self) -> i64 {
        self.samples.iter().map(|s| -s.4).max().unwrap_or(0).max(0)
    }

    fn edit(&self) -> (i64, i64) {
        match &self.kind {
            Kind::Sound(_, s) => (s.skip, s.delay),
            Kind::Video(_) => (self.early(), 0),
        }
    }

    fn write(&self, b: &mut Boxes, id: u32, enabled: bool, movie_duration: u32) {
        let (skip, delay) = self.edit();
        let video = match &self.kind {
            Kind::Video(c) => Some(c),
            Kind::Sound(..) => None,
        };
        b.nest(b"trak", |b| {
            b.full(b"tkhd", 0, if enabled { 3 } else { 2 }, |b| {
                b.u32(0).u32(0).u32(id).u32(0).u32(movie_duration).zeros(8).u16(0);
                b.u16(video.is_none() as u16).u16(if video.is_none() { 0x100 } else { 0 }).u16(0).matrix();
                b.u32(video.map_or(0, |c| c.width) << 16).u32(video.map_or(0, |c| c.height) << 16)
            });
            if skip > 0 || delay > 0 {
                let wait = (delay * 1000 / self.scale) as u32;
                b.nest(b"edts", |b| {
                    b.full(b"elst", 0, 0, |b| {
                        b.u32(1 + (delay > 0) as u32);
                        if delay > 0 {
                            b.u32(wait).u32(u32::MAX).u32(0x10000);
                        }
                        b.u32(movie_duration.saturating_sub(wait)).u32(skip as u32).u32(0x10000)
                    })
                });
            }
            b.nest(b"mdia", |b| {
                b.full(b"mdhd", 1, 0, |b| b.u64(0).u64(0).u32(self.scale as u32).u64(self.duration() as u64).u16(0x55C4).u16(0));
                let (kind, name) = match &self.kind {
                    Kind::Video(_) => (b"vide", "Video"),
                    Kind::Sound(name, _) => (b"soun", name.as_str()),
                };
                b.full(b"hdlr", 0, 0, |b| b.u32(0).bytes(kind).zeros(12).bytes(name.as_bytes()).u8(0));
                b.nest(b"minf", |b| {
                    if video.is_some() {
                        b.full(b"vmhd", 0, 1, |b| b.zeros(8));
                    } else {
                        b.full(b"smhd", 0, 0, |b| b.zeros(4));
                    }
                    b.nest(b"dinf", |b| b.full(b"dref", 0, 0, |b| b.u32(1).full(b"url ", 0, 1, |b| b)));
                    b.nest(b"stbl", |b| self.sample_table(b, video))
                })
            })
        });
    }

    fn sample_table<'a>(&self, b: &'a mut Boxes, video: Option<&Arc<VideoConfig>>) -> &'a mut Boxes {
        b.full(b"stsd", 0, 0, |b| {
            b.u32(1);
            match video {
                Some(c) => video_entry(b, c),
                None => sound_entry(b),
            }
        });
        let s = &self.samples;
        let mut runs: Vec<(u32, u32)> = Vec::new();
        for i in 0..s.len() {
            let delta = s.get(i + 1).map_or(self.last_duration, |n| n.2 - s[i].2) as u32;
            match runs.last_mut() {
                Some(r) if r.1 == delta => r.0 += 1,
                _ => runs.push((1, delta)),
            }
        }
        b.full(b"stts", 0, 0, |b| runs.iter().fold(b.u32(runs.len() as u32), |b, r| b.u32(r.0).u32(r.1)));
        if s.iter().any(|x| x.4 != 0) {
            let early = self.early();
            b.full(b"ctts", 0, 0, |b| s.iter().fold(b.u32(s.len() as u32), |b, x| b.u32(1).u32((x.4 + early) as u32)));
        }
        if s.iter().any(|x| !x.3) {
            let keys: Vec<u32> = (1..).zip(s).filter(|x| x.1.3).map(|x| x.0).collect();
            b.full(b"stss", 0, 0, |b| keys.iter().fold(b.u32(keys.len() as u32), |b, k| b.u32(*k)));
        }
        b.full(b"stsc", 0, 0, |b| b.u32(1).u32(1).u32(1).u32(1));
        b.full(b"stsz", 0, 0, |b| s.iter().fold(b.u32(0).u32(s.len() as u32), |b, x| b.u32(x.1)));
        b.full(b"co64", 0, 0, |b| s.iter().fold(b.u32(s.len() as u32), |b, x| b.u64(x.0)))
    }
}

fn video_entry<'a>(b: &'a mut Boxes, c: &VideoConfig) -> &'a mut Boxes {
    let p = c.params.lock().unwrap();
    let name = match c.codec {
        Codec::H264 => b"avc1",
        Codec::Hevc => b"hvc1",
        Codec::Av1 => b"av01",
    };
    b.nest(name, |b| {
        b.zeros(6).u16(1).zeros(16).u16(c.width as u16).u16(c.height as u16).u32(0x480000).u32(0x480000).u32(0).u16(1).zeros(32);
        b.u16(0x18).u16(0xFFFF);
        let set = |b: &mut Boxes, nal: &[u8]| {
            b.u16(nal.len() as u16).bytes(nal);
        };
        if c.codec == Codec::H264 {
            b.nest(b"avcC", |b| {
                b.u8(1).bytes(&p.sps[1..4]).u8(0xFF).u8(0xE1);
                set(b, &p.sps);
                b.u8(1);
                set(b, &p.pps);
                if matches!(p.sps[1], 100 | 110 | 122 | 144) {
                    b.bytes(&[0xFD, 0xF8, 0xF8, 0]);
                }
                b
            });
        } else if c.codec == Codec::Av1 {
            // Only empty for a header that can't be read, which no player could either.
            b.nest(b"av1C", |b| b.bytes(&crate::av1::config(&p.sps).unwrap_or_default()));
        } else {
            let r = unescape(&p.sps);
            b.nest(b"hvcC", |b| {
                b.u8(1).bytes(&r[3..15]).u16(0xF000).bytes(&[0xFC, 0xFD, 0xF8, 0xF8]).u16(0);
                b.u8((((r[2] >> 1) & 7) + 1) << 3 | (r[2] & 1) << 2 | 3).u8(3);
                for (kind, nal) in [(32, &p.vps), (33, &p.sps), (34, &p.pps)] {
                    b.u8(0x80 | kind).u16(1);
                    set(b, nal);
                }
                b
            });
        }
        b.nest(b"colr", |b| b.bytes(b"nclx").u16(1).u16(1).u16(1).u8(0));
        b.nest(b"pasp", |b| b.u32(1).u32(1))
    })
}

fn sound_entry(b: &mut Boxes) -> &mut Boxes {
    b.nest(b"mp4a", |b| {
        b.zeros(6).u16(1).zeros(8).u16(CHANNELS as u16).u16(16).zeros(4).u32((RATE as u32) << 16);
        b.full(b"esds", 0, 0, |b| {
            b.u8(3).u8(25).u16(0).u8(0).u8(4).u8(17).u8(0x40).u8(0x15).zeros(3).u32(AAC_BITRATE).u32(AAC_BITRATE);
            b.u8(5).u8(2).bytes(&AAC_CONFIG).bytes(&[6, 1, 2])
        })
    })
}

#[derive(Default)]
struct Boxes(Vec<u8>);

impl Boxes {
    fn nest(&mut self, name: &[u8; 4], f: impl FnOnce(&mut Self) -> &mut Self) -> &mut Self {
        let start = self.0.len();
        self.u32(0).bytes(name);
        f(self);
        let size = (self.0.len() - start) as u32;
        self.0[start..start + 4].copy_from_slice(&size.to_be_bytes());
        self
    }
    fn full(&mut self, name: &[u8; 4], version: u8, flags: u32, f: impl FnOnce(&mut Self) -> &mut Self) -> &mut Self {
        self.nest(name, |b| f(b.u32((version as u32) << 24 | flags)))
    }
    fn bytes(&mut self, v: &[u8]) -> &mut Self {
        self.0.extend_from_slice(v);
        self
    }
    fn zeros(&mut self, n: usize) -> &mut Self {
        self.0.resize(self.0.len() + n, 0);
        self
    }
    fn u8(&mut self, v: u8) -> &mut Self {
        self.bytes(&[v])
    }
    fn u16(&mut self, v: u16) -> &mut Self {
        self.bytes(&v.to_be_bytes())
    }
    fn u32(&mut self, v: u32) -> &mut Self {
        self.bytes(&v.to_be_bytes())
    }
    fn u64(&mut self, v: u64) -> &mut Self {
        self.bytes(&v.to_be_bytes())
    }
    fn matrix(&mut self) -> &mut Self {
        self.u32(0x10000).zeros(12).u32(0x10000).zeros(12).u32(0x40000000)
    }
}

/// A clip this program wrote, read back. Other MP4s use more kinds of boxes than this understands and are refused.
/// A sound track that was encoded again, and how many samples come before its start.
pub struct Remade {
    pub packets: Vec<Vec<u8>>,
    pub skip: i64,
}

/// Where a sample of a new clip comes from.
enum From {
    Clip,
    Picture,
    Made,
}

pub struct Clip {
    file: File,
    tracks: Vec<Track>,
}

struct Cursor<'a>(&'a [u8]);

impl<'a> Cursor<'a> {
    fn take(&mut self, n: usize) -> Result<&'a [u8]> {
        let (a, b) = self.0.split_at_checked(n).context("The clip's index is cut short.")?;
        self.0 = b;
        Ok(a)
    }
    fn u16(&mut self) -> Result<u16> {
        Ok(u16::from_be_bytes(self.take(2)?.try_into()?))
    }
    fn u32(&mut self) -> Result<u32> {
        Ok(u32::from_be_bytes(self.take(4)?.try_into()?))
    }
    fn u64(&mut self) -> Result<u64> {
        Ok(u64::from_be_bytes(self.take(8)?.try_into()?))
    }
}

fn children(mut d: &[u8]) -> Result<Vec<(&[u8], &[u8])>> {
    let mut list = Vec::new();
    while !d.is_empty() {
        let mut c = Cursor(d);
        let size = c.u32()? as usize;
        ensure!(size >= 8 && size <= d.len(), "The clip's index is damaged.");
        list.push((&d[4..8], &d[8..size]));
        d = &d[size..];
    }
    Ok(list)
}

fn find<'a>(d: &'a [u8], path: &[&[u8; 4]]) -> Result<&'a [u8]> {
    path.iter().try_fold(d, |d, name| {
        let found = children(d)?.into_iter().find(|c| c.0 == *name);
        Ok(found.with_context(|| format!("The clip has no {}.", String::from_utf8_lossy(*name)))?.1)
    })
}

impl Clip {
    pub fn open(path: &Path) -> Result<Self> {
        let mut file = File::open(path).with_context(|| format!("Couldn't open {}", path.display()))?;
        let end = file.metadata()?.len();
        let mut at = 0;
        let moov = loop {
            ensure!(at + 16 <= end, "This isn't a clip Afterimage made.");
            let mut head = [0; 16];
            file.seek(SeekFrom::Start(at))?;
            file.read_exact(&mut head)?;
            let mut c = Cursor(&head);
            let (short, name) = (c.u32()? as u64, c.take(4)?);
            let size = if short == 1 { c.u64()? } else { short };
            ensure!(size >= 8 && size <= end - at, "The clip is cut short.");
            if name == b"moov" {
                ensure!(size < 1 << 30, "The clip's index is too big.");
                let mut moov = vec![0; size as usize - 8];
                file.seek(SeekFrom::Start(at + 8))?;
                file.read_exact(&mut moov)?;
                break moov;
            }
            at += size;
        };
        let tracks = children(&moov)?.into_iter().filter(|c| c.0 == b"trak").map(|c| read_track(c.1, end)).collect::<Result<Vec<_>>>()?;
        ensure!(tracks.iter().any(|t| matches!(t.kind, Kind::Video(_))), "The clip has no video.");
        Ok(Self { file, tracks })
    }

    fn video(&self) -> &Track {
        self.tracks.iter().find(|t| matches!(t.kind, Kind::Video(_))).unwrap()
    }

    pub fn config(&self) -> &VideoConfig {
        match &self.video().kind {
            Kind::Video(c) => c,
            Kind::Sound(..) => unreachable!(),
        }
    }

    pub fn seconds(&self) -> f64 {
        self.video().duration() as f64 / VIDEO_SCALE as f64
    }

    /// When each frame is shown, in seconds.
    pub fn times(&self) -> Vec<f64> {
        self.video().shown().into_iter().map(|t| t as f64 / VIDEO_SCALE as f64).collect()
    }

    pub fn frames(&self) -> usize {
        self.video().samples.len()
    }

    /// The name and length in seconds of each sound track.
    pub fn sounds(&self) -> Vec<(String, f64)> {
        let sound = |t: &Track| match &t.kind {
            Kind::Sound(name, s) => Some((name.clone(), (t.duration() - s.skip + s.delay) as f64 / RATE as f64)),
            Kind::Video(_) => None,
        };
        self.tracks.iter().filter_map(sound).collect()
    }

    /// Saves the part from `from` to `to` (seconds) without re-encoding. It starts at the keyframe at or before `from`.
    pub fn trim(&mut self, from: f64, to: f64, path: &Path) -> Result<f64> {
        self.save(None, from, to, &[], path)
    }

    /// Like `save_with`, for sounds that are kept as they are or left out.
    pub fn save(&mut self, picture: Option<&mut Clip>, from: f64, to: f64, sounds: &[u32], path: &Path) -> Result<f64> {
        self.save_with(picture, from, to, sounds, path, |_, _, _, _| bail!("The volume can't be changed here."))
    }

    /// Like `trim`, with each sound track at its percentage in `sounds`: 0 leaves it out, and `louder` makes those that aren't
    /// at 100, from the track's number, its percentage and the seconds where it starts and ends. `picture` has the video of just this part, to use instead of the clip's own.
    pub fn save_with(
        &mut self,
        mut picture: Option<&mut Clip>,
        from: f64,
        to: f64,
        sounds: &[u32],
        path: &Path,
        mut louder: impl FnMut(usize, u32, f64, f64) -> Result<Remade>,
    ) -> Result<f64> {
        ensure!(from < to && from < self.seconds(), "The part to keep is empty.");
        let v = self.video();
        let (from, to) = ((from * VIDEO_SCALE as f64) as i64, (to * VIDEO_SCALE as f64) as i64);
        let first = v.samples.iter().rposition(|s| s.3 && s.2 + s.4 <= from).unwrap_or(0);
        let start = match &picture {
            // It begins with the first frame of the part.
            Some(_) => v.shown().into_iter().find(|t| t + VIDEO_SCALE / 1000 >= from).unwrap_or(0),
            None => v.samples[first].2 + v.samples[first].4,
        };
        let mut w = Writer::create(path)?;
        // Sample, new track, new time; written in the order players read them.
        let mut plan = Vec::new();
        let mut made = Vec::new();
        let mut number = 0;
        for t in &self.tracks {
            match &t.kind {
                Kind::Video(_) if picture.is_some() => {
                    let video = picture.as_ref().unwrap().video();
                    let Kind::Video(c) = &video.kind else { unreachable!() };
                    let track = w.add_video(c);
                    plan.extend(video.samples.iter().map(|s| (s.2, track, *s, s.2, From::Picture)));
                }
                Kind::Video(c) => {
                    let track = w.add_video(c);
                    // Up to the last one that's shown in time, as some before it can depend on it. Those shown before the keyframe need what's gone.
                    let end = t.samples.iter().rposition(|s| s.2 + s.4 < to).map_or(0, |i| i + 1).max(first + 1);
                    let (zero, late) = (t.samples[first].2, t.samples[first].4);
                    let kept = t.samples[first..end].iter().filter(|s| s.2 + s.4 >= start);
                    plan.extend(kept.map(|s| (s.2 - zero, track, (s.0, s.1, s.2, s.3, s.4 - late), s.2 - zero, From::Clip)));
                }
                Kind::Sound(name, sound) => {
                    let percent = sounds.get(number).copied().unwrap_or(100);
                    number += 1;
                    if percent == 0 {
                        continue;
                    }
                    if percent != 100 {
                        let seconds = |t: i64| t as f64 / VIDEO_SCALE as f64;
                        let new = louder(number - 1, percent, seconds(start), seconds(to).min(self.seconds()))?;
                        let track = w.add_sound(name, Sound { skip: new.skip, delay: 0 });
                        for (i, p) in (0..).zip(new.packets) {
                            let time = i * AAC_FRAME;
                            plan.push(((time - new.skip) * VIDEO_SCALE / RATE, track, (made.len() as u64, 0, 0, true, 0), time, From::Made));
                            made.push(p);
                        }
                        continue;
                    }
                    // Where the new start falls in this track, counted in its own samples.
                    let at = start * RATE / VIDEO_SCALE + sound.skip - sound.delay;
                    let index = ((at + AAC_FRAME / 2).div_euclid(AAC_FRAME)).max(0);
                    let lead = at - index * AAC_FRAME;
                    let track = w.add_sound(name, Sound { skip: lead.max(0), delay: (-lead).max(0) });
                    let end = to * RATE / VIDEO_SCALE + sound.skip - sound.delay;
                    let kept = t.samples.iter().skip(index as usize).take_while(|s| s.2 < end);
                    plan.extend(kept.map(|s| ((s.2 - at) * VIDEO_SCALE / RATE, track, *s, s.2 - index * AAC_FRAME, From::Clip)));
                }
            }
        }
        plan.sort_by_key(|p| p.0);
        let mut data = Vec::new();
        for (_, track, (offset, size, _, key, late), time, from) in plan {
            data.resize(size as usize, 0);
            let file = match from {
                From::Clip => &mut self.file,
                From::Picture => &mut picture.as_mut().unwrap().file,
                From::Made => {
                    w.write(track, &made[offset as usize], time, key)?;
                    continue;
                }
            };
            file.seek(SeekFrom::Start(offset))?;
            file.read_exact(&mut data)?;
            w.write_late(track, &data, time, late, key)?;
        }
        let seconds = w.tracks.iter().find(|t| matches!(t.kind, Kind::Video(_))).unwrap().duration() as f64 / VIDEO_SCALE as f64;
        w.finish()?;
        Ok(seconds)
    }
}

fn read_track(trak: &[u8], file_size: u64) -> Result<Track> {
    let handler = find(trak, &[b"mdia", b"hdlr"])?;
    let table = find(trak, &[b"mdia", b"minf", b"stbl"])?;
    let mut entry = Cursor(find(table, &[b"stsd"])?);
    entry.take(8)?;
    let size = entry.u32()? as usize;
    let name = entry.take(4)?;
    let body = entry.take(size.checked_sub(8).context("The clip's index is damaged.")?)?;
    let mut times = Vec::new();
    let mut time = 0;
    let mut last = 0;
    let mut c = Cursor(find(table, &[b"stts"])?);
    c.take(4)?;
    for _ in 0..c.u32()? {
        let (count, delta) = (c.u32()?, c.u32()? as i64);
        ensure!(count as u64 <= file_size, "The clip's index is damaged.");
        for _ in 0..count {
            times.push(time);
            time += delta;
        }
        last = delta;
    }
    let keys = match find(table, &[b"stss"]) {
        Ok(d) => {
            let mut c = Cursor(d);
            c.take(4)?;
            let n = c.u32()?;
            Some((0..n).map(|_| c.u32()).collect::<Result<std::collections::HashSet<_>>>()?)
        }
        Err(_) => None,
    };
    // How much later frames are shown that aren't stored in that order.
    let mut late: Vec<i64> = Vec::new();
    if let Ok(d) = find(table, &[b"ctts"]) {
        let mut c = Cursor(d);
        c.take(4)?;
        for _ in 0..c.u32()? {
            let (count, by) = (c.u32()? as usize, c.u32()? as i32 as i64);
            ensure!(late.len() + count <= times.len(), "The clip's index is damaged.");
            late.resize(late.len() + count, by);
        }
        // The first one that's shown is at 0.
        let first = times.iter().zip(&late).map(|(t, l)| t + l).min().unwrap_or(0);
        late.iter_mut().for_each(|l| *l -= first);
    }
    let mut sizes = Cursor(find(table, &[b"stsz"])?);
    sizes.take(4)?;
    let same = sizes.u32()?;
    let count = sizes.u32()? as usize;
    ensure!(count == times.len(), "The clip's index is damaged.");
    let (list, wide) = match find(table, &[b"co64"]) {
        Ok(d) => (d, true),
        Err(_) => (find(table, &[b"stco"])?, false),
    };
    let mut chunks = Cursor(list);
    chunks.take(4)?;
    let mut left = chunks.u32()?;
    let mut runs = Cursor(find(table, &[b"stsc"])?);
    runs.take(4)?;
    // From which chunk on there are how many samples in each.
    let runs = (0..runs.u32()?).map(|_| Ok((runs.u32()?, runs.u32()?, runs.u32()?))).collect::<Result<Vec<(u32, u32, u32)>>>()?;
    let (mut chunk, mut run, mut room, mut offset) = (0, 0, 0, 0);
    // The clock everything is counted in: this program's own for each kind of track.
    let mut clock = Cursor(find(trak, &[b"mdia", b"mdhd"])?);
    let long = clock.take(4)?[0] == 1;
    clock.take(if long { 16 } else { 8 })?;
    let clock = clock.u32()? as i64;
    let own = if handler.get(8..12) == Some(b"vide") { VIDEO_SCALE } else { RATE };
    ensure!(clock > 0 && (own == VIDEO_SCALE || clock == RATE), "The clip's sound isn't in a format this program reads.");
    let convert = |t: i64| (t as i128 * own as i128 / clock as i128) as i64;
    let last = convert(last);
    let mut samples = Vec::with_capacity(count);
    for (i, t) in times.into_iter().enumerate() {
        while room == 0 {
            ensure!(left > 0, "The clip's index is damaged.");
            (left, chunk) = (left - 1, chunk + 1);
            offset = if wide { chunks.u64()? } else { chunks.u32()? as u64 };
            while runs.get(run + 1).is_some_and(|r| r.0 <= chunk) {
                run += 1;
            }
            room = runs.get(run).context("The clip's index is damaged.")?.1;
        }
        let size = if same > 0 { same } else { sizes.u32()? };
        let end = offset.checked_add(size as u64).filter(|e| *e <= file_size).context("The clip is cut short.")?;
        samples.push((offset, size, convert(t), keys.as_ref().is_none_or(|k| k.contains(&(i as u32 + 1))), late.get(i).map_or(0, |l| convert(t + l) - convert(t))));
        (offset, room) = (end, room - 1);
    }
    let (kind, scale) = match handler.get(8..12) {
        Some(b"vide") => {
            let codec = match name {
                b"avc1" => Codec::H264,
                b"hvc1" => Codec::Hevc,
                b"av01" => Codec::Av1,
                _ => bail!("The clip's video format isn't supported."),
            };
            let mut c = Cursor(body);
            c.take(24)?;
            let (w, h) = (c.u16()? as u32, c.u16()? as u32);
            c.take(50)?;
            let config = VideoConfig::new(codec, w, h, (VIDEO_SCALE / last.max(1)).clamp(1, 1000) as u32);
            *config.params.lock().unwrap() = read_params(c.0, codec)?;
            (Kind::Video(config), VIDEO_SCALE)
        }
        Some(b"soun") => {
            let mut sound = Sound::default();
            if let Ok(d) = find(trak, &[b"edts", b"elst"]) {
                let mut c = Cursor(d);
                c.take(4)?;
                for _ in 0..c.u32()? {
                    let (length, media) = (c.u32()? as i64, c.u32()?);
                    c.take(4)?;
                    if media == u32::MAX {
                        sound.delay = length * RATE / 1000;
                    } else {
                        sound.skip = media as i64;
                    }
                }
            }
            let text = handler.get(24..).unwrap_or_default();
            (Kind::Sound(String::from_utf8_lossy(text).trim_end_matches('\0').into(), sound), RATE)
        }
        _ => bail!("The clip has a track that isn't video or sound."),
    };
    Ok(Track { kind, scale, last_duration: last, samples })
}

fn read_params(boxes: &[u8], codec: Codec) -> Result<Params> {
    let name = match codec {
        Codec::H264 => b"avcC",
        Codec::Hevc => b"hvcC",
        Codec::Av1 => b"av1C",
    };
    read_setup(find(boxes, &[name])?, codec)
}

/// The decoder's settings, as MP4 and MKV files both keep them.
pub fn read_setup(setup: &[u8], codec: Codec) -> Result<Params> {
    let nal = |c: &mut Cursor| -> Result<Vec<u8>> {
        let n = c.u16()? as usize;
        Ok(c.take(n)?.to_vec())
    };
    let mut p = Params::default();
    let mut c = Cursor(setup);
    let four_bytes = |b: u8| b & 3 == 3;
    match codec {
        Codec::Av1 => p.sps = setup.get(4..).unwrap_or_default().to_vec(),
        Codec::H264 => {
            ensure!(four_bytes(c.take(6)?[4]), "The clip's video is stored in a way this program doesn't read.");
            p.sps = nal(&mut c)?;
            c.take(1)?;
            p.pps = nal(&mut c)?;
        }
        Codec::Hevc => {
            let head = c.take(23)?;
            ensure!(four_bytes(head[21]), "The clip's video is stored in a way this program doesn't read.");
            for _ in 0..head[22] {
                let kind = c.take(1)?[0] & 0x3F;
                for _ in 0..c.u16()? {
                    let one = nal(&mut c)?;
                    let slot = match kind {
                        32 => &mut p.vps,
                        33 => &mut p.sps,
                        34 => &mut p.pps,
                        _ => continue,
                    };
                    if slot.is_empty() {
                        *slot = one;
                    }
                }
            }
        }
    }
    let least = if codec == Codec::Hevc { 14 } else { 3 };
    ensure!(unescape(&p.sps).len() > least && (codec == Codec::Av1 || !p.pps.is_empty()), "The clip's index is damaged.");
    Ok(p)
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use crate::media::{Frame, SECOND, to_mp4};
    use crate::replay::{Recorder, Replay};
    use std::process::Command;

    fn run(program: &str, args: &[&str]) -> String {
        let out = Command::new(program).args(args).output().expect("ffmpeg is needed for this test");
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
        assert!(out.stderr.is_empty(), "{}", String::from_utf8_lossy(&out.stderr));
        String::from_utf8(out.stdout).unwrap()
    }

    /// SVT-AV1 always talks, so only whether it worked counts.
    fn run_quietly(args: &[&str]) {
        let out = Command::new("ffmpeg").args(args).output().expect("ffmpeg is needed for this test");
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    }

    /// Six seconds of real video (one picture per packet) and sound from ffmpeg.
    fn footage(dir: &Path, codec: Codec) -> (Vec<Frame>, Vec<Vec<u8>>) {
        let (lib, format, ext) = match codec {
            Codec::H264 => ("libx264", "h264", "h264"),
            Codec::Hevc => ("libx265", "hevc", "hevc"),
            Codec::Av1 => ("libsvtav1", "ivf", "ivf"),
        };
        let raw = dir.join(format!("in.{ext}"));
        let raw = raw.to_str().unwrap();
        let mut args = vec!["-v", "error", "-y", "-f", "lavfi", "-i", "testsrc2=s=320x180:r=60:d=6", "-pix_fmt", "yuv420p", "-c:v", lib];
        args.extend(match codec {
            Codec::H264 => ["-x264-params", "keyint=60:bframes=0:scenecut=0:aud=1"],
            Codec::Hevc => ["-x265-params", "keyint=60:bframes=0:scenecut=0:aud=1:log-level=none"],
            // Every picture is shown when it's decoded, like from a graphics card.
            Codec::Av1 => ["-svtav1-params", "keyint=60:pred-struct=1:rtc=1"],
        });
        args.extend(["-f", format, raw]);
        run_quietly(&args);
        let data = std::fs::read(raw).unwrap();
        let aud: &[u8] = if codec == Codec::H264 { &[0, 0, 0, 1, 0x09] } else { &[0, 0, 0, 1, 0x46] };
        let mut pictures: Vec<&[u8]> = Vec::new();
        if codec == Codec::Av1 {
            let mut at = 32;
            while at < data.len() {
                let size = u32::from_le_bytes(data[at..at + 4].try_into().unwrap()) as usize;
                pictures.push(&data[at + 12..at + 12 + size]);
                at += 12 + size;
            }
        } else {
            let mut starts: Vec<usize> = (0..data.len() - 5).filter(|i| data[*i..].starts_with(aud)).collect();
            starts.push(data.len());
            pictures.extend(starts.windows(2).map(|w| &data[w[0]..w[1]]));
        }
        let config = VideoConfig::new(codec, 320, 180, 60);
        let frames = pictures.into_iter().zip(0..).map(|(raw, i)| {
            let (data, key) = to_mp4(raw, codec, &mut config.params.lock().unwrap());
            Frame { pts: 5 * SECOND + i * SECOND / 60, key, data, config: config.clone() }
        });
        let frames: Vec<_> = frames.collect();
        let adts = dir.join("in.aac");
        let adts = adts.to_str().unwrap();
        run("ffmpeg", &["-v", "error", "-y", "-f", "lavfi", "-i", "sine=440:r=48000:d=8", "-ac", "2", "-c:a", "aac", "-b:a", "192k", adts]);
        let data = std::fs::read(adts).unwrap();
        let mut packets = Vec::new();
        let mut at = 0;
        while at < data.len() {
            let len = (data[at + 3] as usize & 3) << 11 | (data[at + 4] as usize) << 3 | data[at + 5] as usize >> 5;
            packets.push(data[at + 7..at + len].to_vec());
            at += len;
        }
        assert_eq!(frames.len(), 360);
        (frames, packets)
    }

    fn length(path: &str, stream: &str) -> f64 {
        let args = ["-v", "error", "-select_streams", stream, "-show_entries", "stream=duration", "-of", "csv=p=0", path];
        run("ffprobe", &args).trim().trim_end_matches(',').parse().unwrap()
    }

    fn check(path: &Path, seconds: f64) {
        let p = path.to_str().unwrap();
        // Decoding everything prints an error for any frame that isn't right.
        run("ffmpeg", &["-v", "error", "-xerror", "-i", p, "-map", "0", "-f", "null", "-"]);
        assert!((length(p, "v:0") - seconds).abs() < 0.03, "video {} for {seconds}", length(p, "v:0"));
        assert!((length(p, "a:0") - seconds).abs() < 0.06, "sound {} for {seconds}", length(p, "a:0"));
    }

    /// Six seconds with sound.
    pub fn sample(path: &Path, codec: Codec) {
        let dir = path.with_extension("work");
        std::fs::create_dir_all(&dir).unwrap();
        let (frames, packets) = footage(&dir, codec);
        let origin = frames[0].pts;
        let mut recorder = Recorder::new(path.into(), vec!["System"]);
        for f in &frames {
            recorder.push(f, &[("System", origin)]).unwrap();
        }
        for (i, p) in packets.iter().enumerate().take_while(|(i, _)| *i as i64 * AAC_FRAME < 6 * RATE) {
            recorder.push_sound(origin, "System", i as i64, p).unwrap();
        }
        recorder.finish().unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
    }

    fn round_trip(codec: Codec) {
        let dir = std::env::temp_dir().join(format!("afterimage-test-{codec:?}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (frames, packets) = footage(&dir, codec);
        // The sound starts 0.71 s before the video, so it doesn't line up with a packet.
        let origin = frames[0].pts - 7_100_000;
        let mut replay = Replay::new(3);
        let mut recorder = Recorder::new(dir.join("rec.mp4"), vec!["System"]);
        let mut next = 0;
        for f in &frames {
            while origin + next as i64 * AAC_FRAME * SECOND / RATE <= f.pts {
                replay.push_sound("System", origin, next as i64, &packets[next]);
                recorder.push_sound(origin, "System", next as i64, &packets[next]).unwrap();
                next += 1;
            }
            replay.push(f);
            recorder.push(f, &[("System", origin)]).unwrap();
        }
        let clip = dir.join("clip.mp4");
        let seconds = replay.snapshot().unwrap().write(&clip).unwrap();
        assert!((3.0..4.1).contains(&seconds), "{seconds}");
        check(&clip, seconds);
        let (rec, _) = recorder.finish().unwrap();
        check(&rec, 6.0);

        let mut c = Clip::open(&rec).unwrap();
        assert_eq!((c.frames(), c.config().width, c.config().fps), (360, 320, 60));
        assert_eq!(c.sounds()[0].0, "System");
        let cut = dir.join("cut.mp4");
        // Keyframes are a second apart: 2.5 goes back to 2.
        let seconds = c.trim(2.5, 4.5, &cut).unwrap();
        assert!((seconds - 2.5).abs() < 0.02, "{seconds}");
        check(&cut, 2.5);
        let again = dir.join("again.mp4");
        Clip::open(&cut).unwrap().trim(1.0, 2.0, &again).unwrap();
        check(&again, 1.0);
        assert!(c.trim(9.0, 9.0, &dir.join("none.mp4")).is_err());

        let whole = std::fs::read(&rec).unwrap();
        for cut in [0, 10, 40, whole.len() / 2, whole.len() - 3] {
            let broken = dir.join("broken.mp4");
            std::fs::write(&broken, &whole[..cut]).unwrap();
            assert!(Clip::open(&broken).is_err(), "cut at {cut}");
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn h264_clips_play_and_trim() {
        round_trip(Codec::H264);
    }

    #[test]
    fn av1_clips_play_and_trim() {
        round_trip(Codec::Av1);
    }

    #[test]
    fn hevc_clips_play_and_trim() {
        round_trip(Codec::Hevc);
    }
}
