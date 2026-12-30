use crate::media::{AAC_FRAME, CHANNELS, Frame, RATE, SECOND, VideoConfig};
use crate::mp4::{Sound, Writer};
use anyhow::{Context, Result, ensure};
use std::{collections::VecDeque, path::Path, sync::Arc, time::Duration};

/// Footage is kept in blocks this big, so hours of small frames don't leave holes in memory.
const BLOCK: usize = 4_000_000;

struct Kept {
    pts: i64,
    key: bool,
    block: u64,
    at: usize,
    len: usize,
}

pub struct Packets {
    pub name: &'static str,
    pub origin: i64,
    pub list: VecDeque<(i64, Box<[u8]>)>,
}

/// The newest stretch of encoded video and sound. Starts on a keyframe, so a clip needs no re-encoding.
pub struct Replay {
    pub seconds: i64,
    config: Option<Arc<VideoConfig>>,
    frames: VecDeque<Kept>,
    blocks: VecDeque<Arc<Vec<u8>>>,
    first_block: u64,
    open: Vec<u8>,
    sounds: Vec<Packets>,
}

pub struct Snapshot {
    config: Arc<VideoConfig>,
    frames: Vec<(i64, bool, Arc<Vec<u8>>, usize, usize)>,
    sounds: Vec<Packets>,
}

impl Replay {
    pub fn new(seconds: i64) -> Self {
        Self {
            seconds,
            config: None,
            frames: VecDeque::new(),
            blocks: VecDeque::new(),
            first_block: 0,
            open: Vec::new(),
            sounds: Vec::new(),
        }
    }

    pub fn clear(&mut self) {
        *self = Self::new(self.seconds);
    }

    pub fn buffered(&self) -> f64 {
        match (self.frames.front(), self.frames.back()) {
            (Some(a), Some(b)) => (b.pts - a.pts) as f64 / SECOND as f64,
            _ => 0.0,
        }
    }

    pub fn bytes(&self) -> usize {
        self.frames.iter().map(|f| f.len).sum::<usize>()
            + self.sounds.iter().flat_map(|s| &s.list).map(|p| p.1.len()).sum::<usize>()
    }

    fn open_id(&self) -> u64 {
        self.first_block + self.blocks.len() as u64
    }

    pub fn push(&mut self, f: &Frame) {
        // Another encoder's video can't be joined to what's here.
        if self.config.as_ref().is_some_and(|c| !Arc::ptr_eq(c, &f.config)) {
            self.clear();
        }
        if self.frames.is_empty() && !f.key {
            return;
        }
        self.config = Some(f.config.clone());
        if self.open.capacity() == 0 || self.open.len() + f.data.len() > self.open.capacity() {
            let full = std::mem::replace(&mut self.open, Vec::with_capacity(BLOCK.max(f.data.len())));
            if full.capacity() > 0 {
                self.blocks.push_back(Arc::new(full));
            }
        }
        self.frames.push_back(Kept { pts: f.pts, key: f.key, block: self.open_id(), at: self.open.len(), len: f.data.len() });
        self.open.extend_from_slice(&f.data);
        self.trim();
    }

    pub fn push_sound(&mut self, name: &'static str, origin: i64, index: i64, data: &[u8]) {
        let track = match self.sounds.iter_mut().position(|s| s.name == name && s.origin == origin) {
            Some(i) => &mut self.sounds[i],
            None => {
                self.sounds.retain(|s| s.name != name);
                self.sounds.push(Packets { name, origin, list: VecDeque::new() });
                self.sounds.last_mut().unwrap()
            }
        };
        track.list.push_back((index, data.into()));
    }

    fn trim(&mut self) {
        let cutoff = self.frames.back().unwrap().pts - self.seconds * SECOND;
        // From the last keyframe at or before the cutoff, so a clip is never shorter than asked for.
        let keep = self.frames.iter().take_while(|f| f.pts <= cutoff).enumerate().filter(|(_, f)| f.key).last().map_or(0, |(i, _)| i);
        if keep == 0 {
            return;
        }
        self.frames.drain(..keep);
        let front = &self.frames[0];
        while self.first_block < front.block {
            self.blocks.pop_front();
            self.first_block += 1;
        }
        for s in &mut self.sounds {
            let first = (front.pts - s.origin) * RATE / SECOND / AAC_FRAME - 2;
            while s.list.front().is_some_and(|p| p.0 < first) {
                s.list.pop_front();
            }
        }
    }

    pub fn snapshot(&self) -> Result<Snapshot> {
        let config = self.config.clone().filter(|_| !self.frames.is_empty()).context("Nothing has been recorded yet.")?;
        let open = Arc::new(self.open.clone());
        let frames = self
            .frames
            .iter()
            .map(|f| {
                let block = self.blocks.get((f.block - self.first_block) as usize).unwrap_or(&open);
                (f.pts, f.key, block.clone(), f.at, f.len)
            })
            .collect();
        let sounds = self.sounds.iter().map(|s| Packets { name: s.name, origin: s.origin, list: s.list.clone() }).collect();
        Ok(Snapshot { config, frames, sounds })
    }
}

impl Snapshot {
    /// When it starts and ends, on the pictures' clock.
    pub fn span(&self) -> (i64, i64) {
        (self.frames[0].0, self.frames.last().unwrap().0)
    }

    /// Writes the clip and returns its length in seconds. Leaves nothing behind when it fails.
    pub fn write(&self, path: &Path) -> Result<f64> {
        self.write_all(path).inspect_err(|_| {
            let _ = std::fs::remove_file(crate::mp4::part(path));
        })
    }

    fn write_all(&self, path: &Path) -> Result<f64> {
        let start = self.frames[0].0;
        let end = self.frames.last().unwrap().0 + SECOND / self.config.fps as i64;
        let mut w = Writer::create(path)?;
        let video = w.add_video(&self.config);
        let mut sounds: Vec<_> = self
            .sounds
            .iter()
            .filter(|s| !s.list.is_empty())
            .map(|s| {
                let placed = Placement::new(s.origin, start);
                (w.add_sound(s.name, placed.sound()), placed, s.list.iter().peekable())
            })
            .collect();
        for (pts, key, block, at, len) in &self.frames {
            for (track, placed, list) in &mut sounds {
                while let Some((index, data)) = list.next_if(|p| placed.time(p.0) <= *pts) {
                    if *index >= placed.first {
                        w.write(*track, data, (index - placed.first) * AAC_FRAME, true)?;
                    }
                }
            }
            w.write(video, &block[*at..at + len], video_time(pts - start), *key)?;
        }
        for (track, placed, list) in &mut sounds {
            for (index, data) in list.take_while(|p| placed.time(p.0) < end) {
                if *index >= placed.first {
                    w.write(*track, data, (index - placed.first) * AAC_FRAME, true)?;
                }
            }
        }
        w.finish()?;
        Ok((end - start) as f64 / SECOND as f64)
    }
}

pub fn video_time(ticks: i64) -> i64 {
    (ticks as f64 * crate::mp4::VIDEO_SCALE as f64 / SECOND as f64).round() as i64
}

/// Where a sound track sits against the first video frame. AAC packets start every 21 ms, so the nearest one is taken
/// and the rest is written into the file as a small offset.
pub struct Placement {
    origin: i64,
    pub first: i64,
    lead: i64,
}

impl Placement {
    pub fn new(origin: i64, start: i64) -> Self {
        let sample = (start - origin) as f64 * RATE as f64 / SECOND as f64;
        let first = (sample / AAC_FRAME as f64).round() as i64;
        // Sound that began later than the video starts at its own first packet.
        let first = first.max(0);
        Self { origin, first, lead: sample.round() as i64 - first * AAC_FRAME }
    }

    pub fn time(&self, index: i64) -> i64 {
        self.origin + index * AAC_FRAME * SECOND / RATE
    }

    pub fn sound(&self) -> Sound {
        Sound { skip: self.lead.max(0), delay: (-self.lead).max(0) }
    }
}

/// Records to a file as it happens.
pub struct Recorder {
    writer: Option<Writer>,
    path: std::path::PathBuf,
    config: Option<Arc<VideoConfig>>,
    start: i64,
    last: i64,
    video: usize,
    names: Vec<&'static str>,
    sounds: Vec<(&'static str, usize, i64, Placement)>,
    /// Sound can get here before the picture it belongs to, which is still in the encoder.
    early: VecDeque<(i64, &'static str, i64, Box<[u8]>)>,
    skipped: u32,
}

impl Recorder {
    pub fn new(path: std::path::PathBuf, names: Vec<&'static str>) -> Self {
        Self {
            writer: None,
            path,
            config: None,
            start: 0,
            last: 0,
            video: 0,
            names,
            sounds: Vec::new(),
            early: VecDeque::new(),
            skipped: 0,
        }
    }

    /// How long it has been recording. Frames only come when the screen changes, so the last one can be old.
    pub fn elapsed(&self, now: i64) -> f64 {
        if self.writer.is_some() { (now - self.start).max(0) as f64 / SECOND as f64 } else { 0.0 }
    }

    /// The newest `length` seconds, in milliseconds from the start. None before there's anything.
    pub fn newest(&self, now: i64, length: i64) -> Option<(i64, i64)> {
        let end = (self.elapsed(now) * 1000.0) as i64;
        (end > 0).then_some(((end - length * 1000).max(0), end))
    }

    /// The recording doesn't wait for a sound that stopped before it could begin.
    pub fn lost_sound(&mut self, name: &str) {
        self.names.retain(|n| *n != name);
    }

    /// When it started and got to, on the pictures' clock.
    pub fn span(&self) -> (i64, i64) {
        (self.start, self.last)
    }

    pub fn seconds(&self) -> f64 {
        (self.last - self.start) as f64 / SECOND as f64
    }

    /// True when it needs a keyframe to begin.
    pub fn push(&mut self, f: &Frame, origins: &[(&'static str, i64)]) -> Result<bool> {
        if self.writer.is_none() {
            // Every track has to be in place before the first frame.
            let found: Vec<_> = self.names.iter().filter_map(|n| origins.iter().find(|o| o.0 == *n)).collect();
            if found.len() < self.names.len() {
                return Ok(false);
            }
            if !f.key {
                self.skipped += 1;
                return Ok(self.skipped % 30 == 1);
            }
            let mut w = Writer::create(&self.path)?;
            self.video = w.add_video(&f.config);
            for (name, origin) in found {
                let placed = Placement::new(*origin, f.pts);
                self.sounds.push((name, w.add_sound(name, placed.sound()), *origin, placed));
            }
            self.start = f.pts;
            self.config = Some(f.config.clone());
            self.writer = Some(w);
            for (origin, name, index, data) in std::mem::take(&mut self.early) {
                self.push_sound(origin, name, index, &data)?;
            }
        }
        ensure!(self.config.as_ref().is_some_and(|c| Arc::ptr_eq(c, &f.config)), "The screen changed during the recording.");
        self.last = f.pts;
        self.writer.as_mut().unwrap().write(self.video, &f.data, video_time(f.pts - self.start), f.key)?;
        Ok(false)
    }

    pub fn push_sound(&mut self, origin: i64, name: &'static str, index: i64, data: &[u8]) -> Result<()> {
        let Some(w) = &mut self.writer else {
            // About two seconds of each track.
            if self.early.len() >= 100 * self.names.len().max(2) {
                self.early.pop_front();
            }
            self.early.push_back((origin, name, index, data.into()));
            return Ok(());
        };
        if let Some((_, track, _, placed)) = self.sounds.iter().find(|s| s.0 == name && s.2 == origin)
            && index >= placed.first
        {
            w.write(*track, data, (index - placed.first) * AAC_FRAME, true)?;
        } else if origin > self.start && !self.sounds.iter().any(|s| s.0 == name && s.2 == origin) {
            // An app that made its first sound during the recording.
            let placed = Placement::new(origin, self.start);
            let track = w.add_sound(name, placed.sound());
            w.write(track, data, index * AAC_FRAME, true)?;
            self.sounds.push((name, track, origin, placed));
        }
        Ok(())
    }

    /// Leaves no file behind.
    pub fn discard(self) {
        if self.writer.is_some() {
            drop(self.writer);
            let _ = std::fs::remove_file(crate::mp4::part(&self.path));
        }
    }

    pub fn finish(self) -> Result<(std::path::PathBuf, f64)> {
        let seconds = self.seconds();
        self.writer.context("Nothing was recorded.")?.finish()?;
        Ok((self.path, seconds))
    }
}

/// How long to wait before trying to start capture again after it stopped by itself.
#[derive(Default)]
pub struct Retries(usize);

impl Retries {
    const WAITS: [u64; 5] = [3, 10, 30, 60, 120];

    /// `ran` is how long capture had worked, None when it didn't even start. None when it's time to give up.
    pub fn next(&mut self, ran: Option<Duration>) -> Option<Duration> {
        if ran.is_some_and(|r| r > Duration::from_secs(60)) {
            self.0 = 0;
        }
        self.0 += 1;
        Self::WAITS.get(self.0 - 1).map(|s| Duration::from_secs(*s))
    }

    pub fn first(&self) -> bool {
        self.0 == 1
    }
}

/// How loud the loudest sample is, in dB.
pub fn peak_db(samples: &[f32]) -> f32 {
    20.0 * samples.iter().fold(0f32, |m, s| m.max(s.abs())).max(1e-5).log10()
}

const _: () = assert!(CHANNELS == 2);

#[cfg(test)]
mod tests {
    use super::*;
    use crate::media::Codec;

    fn frame(config: &Arc<VideoConfig>, i: i64) -> Frame {
        Frame { pts: 1000 + i * SECOND / 60, key: i % 60 == 0, data: vec![i as u8; 30_000], config: config.clone() }
    }

    #[test]
    fn keeps_the_newest_seconds_from_a_keyframe() {
        let config = VideoConfig::new(Codec::H264, 64, 64, 60);
        let mut r = Replay::new(5);
        r.push(&frame(&config, 1));
        assert_eq!(r.buffered(), 0.0, "nothing before the first keyframe");
        for i in 0..60 * 20 {
            r.push_sound("System", 0, i, &[1; 300]);
            r.push(&frame(&config, i));
        }
        assert!(r.buffered() >= 5.0 && r.buffered() < 6.1, "{}", r.buffered());
        assert!(r.frames[0].key);
        assert!(r.blocks.len() < 5, "old blocks are let go: {}", r.blocks.len());
        let s = r.snapshot().unwrap();
        for (pts, _, block, at, len) in &s.frames {
            let i = (pts - 1000) * 60 / SECOND;
            let i = if frame(&config, i).pts == *pts { i } else { i + 1 };
            assert!(block[*at..at + len].iter().all(|b| *b == i as u8));
        }
        r.push(&frame(&VideoConfig::new(Codec::H264, 64, 64, 60), 0));
        assert_eq!(r.buffered(), 0.0, "another encoder starts over");
    }

    #[test]
    fn retries_give_up_unless_capture_worked_for_a_while() {
        let mut r = Retries::default();
        let waits: Vec<_> = std::iter::from_fn(|| r.next(None)).map(|d| d.as_secs()).collect();
        assert_eq!(waits, [3, 10, 30, 60, 120]);
        assert_eq!(r.next(Some(Duration::from_secs(61))), Some(Duration::from_secs(3)));
        assert!(r.first());
        assert_eq!(r.next(Some(Duration::from_secs(5))), Some(Duration::from_secs(10)));
    }

    fn config() -> Arc<VideoConfig> {
        let config = VideoConfig::new(Codec::H264, 64, 64, 60);
        *config.params.lock().unwrap() = crate::media::Params { vps: vec![], sps: vec![0x67, 100, 0, 40, 1], pps: vec![0x68, 1] };
        config
    }

    #[test]
    fn an_app_can_join_a_recording() {
        let path = std::env::temp_dir().join(format!("joined-{}.mp4", std::process::id()));
        let config = config();
        let mut r = Recorder::new(path.clone(), vec!["System"]);
        for i in 0..240 {
            r.push(&frame(&config, i), &[("System", 0)]).unwrap();
        }
        for i in 0..150 {
            r.push_sound(0, "System", i, &[1; 300]).unwrap();
        }
        for i in 0..47 {
            r.push_sound(2 * SECOND, "Game", i, &[2; 300]).unwrap();
        }
        r.finish().unwrap();
        let clip = crate::mp4::Clip::open(&path).unwrap();
        let sounds = clip.sounds();
        assert_eq!((sounds.len(), sounds[1].0.as_str()), (2, "Game"));
        // Two seconds of nothing, then one of sound.
        assert!((sounds[1].1 - 3.0).abs() < 0.03, "{}", sounds[1].1);
        drop(clip);
        std::fs::remove_file(&path).unwrap();
    }

    #[test]
    fn a_recording_goes_on_without_a_sound_that_died() {
        let path = std::env::temp_dir().join(format!("recorder-{}.mp4", std::process::id()));
        let config = config();
        let mut r = Recorder::new(path.clone(), vec!["System", "Microphone"]);
        // The system sound began, then stopped for good; the microphone hasn't begun yet.
        let mut origins = vec![("System", 0)];
        assert!(!r.push(&frame(&config, 0), &origins).unwrap(), "waits for the microphone");
        r.lost_sound("System");
        origins.push(("Microphone", 5));
        assert!(r.push(&frame(&config, 1), &origins).unwrap(), "asks for a keyframe once it can begin");
        assert!(!r.push(&frame(&config, 2), &origins).unwrap(), "and only once");
        assert_eq!(r.elapsed(SECOND), 0.0);
        // Its sound gets here before the keyframe does.
        for i in 45..50 {
            r.push_sound(5, "Microphone", i, &[1; 300]).unwrap();
        }
        for i in 60..120 {
            r.push(&frame(&config, i), &origins).unwrap();
        }
        r.push_sound(5, "Microphone", 50, &[1; 300]).unwrap();
        r.push_sound(0, "System", 50, &[1; 300]).unwrap();
        assert!((r.elapsed(SECOND * 9) - 8.0).abs() < 0.01);
        r.finish().unwrap();
        let clip = crate::mp4::Clip::open(&path).unwrap();
        assert_eq!((clip.frames(), clip.times()[0]), (60, 0.0));
        assert!((clip.times()[59] - 59.0 / 60.0).abs() < 0.001);
        let sounds = clip.sounds();
        assert_eq!(sounds.len(), 1);
        assert_eq!(sounds[0].0, "Microphone");
        // Packets 47 to 50: the ones from the keyframe on.
        assert!((sounds[0].1 - 4.0 * 1024.0 / 48000.0).abs() < 0.02, "{}", sounds[0].1);
        std::fs::remove_file(&path).unwrap();
    }
}
