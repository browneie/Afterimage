use std::sync::{Arc, Mutex};

/// Times are in 100 ns steps on Windows' performance counter, which screen frames and sound both use.
pub const SECOND: i64 = 10_000_000;
pub const RATE: i64 = 48_000;
pub const CHANNELS: usize = 2;
pub const AAC_FRAME: i64 = 1024;
pub const AAC_BITRATE: u32 = 192_000;
/// AAC LC, 48 kHz, stereo.
pub const AAC_CONFIG: [u8; 2] = [0x11, 0x90];

#[derive(Clone, Copy, PartialEq, Eq, Debug, serde::Serialize, serde::Deserialize)]
pub enum Codec {
    H264,
    Hevc,
    Av1,
}

impl Codec {
    pub fn name(self) -> &'static str {
        match self {
            Codec::H264 => "H.264",
            Codec::Hevc => "HEVC",
            Codec::Av1 => "AV1",
        }
    }

    /// The room it needs for the same picture, next to H.264.
    pub fn needs(self) -> f64 {
        match self {
            Codec::H264 => 1.0,
            Codec::Hevc => 0.7,
            Codec::Av1 => 0.55,
        }
    }
}

/// The decoder settings an encoder writes into its stream. They go in the MP4's header.
#[derive(Clone, Default, PartialEq, Debug)]
pub struct Params {
    pub vps: Vec<u8>,
    /// For AV1 this is its sequence header, and the others stay empty.
    pub sps: Vec<u8>,
    pub pps: Vec<u8>,
}

pub struct VideoConfig {
    pub codec: Codec,
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub params: Mutex<Params>,
}

impl VideoConfig {
    pub fn new(codec: Codec, width: u32, height: u32, fps: u32) -> Arc<Self> {
        Arc::new(Self { codec, width, height, fps, params: Mutex::default() })
    }

    pub fn ready(&self) -> bool {
        let p = self.params.lock().unwrap();
        !p.sps.is_empty()
            && match self.codec {
                Codec::H264 => !p.pps.is_empty(),
                Codec::Hevc => !p.pps.is_empty() && !p.vps.is_empty(),
                Codec::Av1 => true,
            }
    }
}

#[derive(Clone, Copy, PartialEq, Debug, serde::Serialize, serde::Deserialize)]
pub enum Quality {
    Medium,
    High,
    VeryHigh,
    Ultra,
}

impl Quality {
    fn bits_per_pixel(self) -> f64 {
        match self {
            Self::Medium => 0.04,
            Self::High => 0.07,
            Self::VeryHigh => 0.1,
            Self::Ultra => 0.15,
        }
    }
}

/// The same rules as the other apps'.
pub fn bitrate(width: u32, height: u32, fps: u32, codec: Codec, quality: Quality) -> u32 {
    let bps = width as f64 * height as f64 * fps as f64 * quality.bits_per_pixel() * codec.needs();
    bps.clamp(2_000_000.0, 150_000_000.0) as u32
}

fn split(d: &[u8]) -> Vec<&[u8]> {
    let annex_b = d.starts_with(&[0, 0, 1]) || d.starts_with(&[0, 0, 0, 1]);
    let mut units = Vec::new();
    if !annex_b {
        let mut p = 0;
        while p + 4 <= d.len() {
            let len = u32::from_be_bytes(d[p..p + 4].try_into().unwrap()) as usize;
            if len == 0 || len > d.len() - p - 4 {
                break;
            }
            units.push(&d[p + 4..p + 4 + len]);
            p += 4 + len;
        }
        return units;
    }
    let mut start = None;
    let mut i = 0;
    while i + 2 < d.len() {
        if d[i..].starts_with(&[0, 0, 1]) {
            if let Some(s) = start {
                let mut end = i;
                while end > s && d[end - 1] == 0 {
                    end -= 1;
                }
                units.push(&d[s..end]);
            }
            i += 3;
            start = Some(i);
        } else {
            i += 1;
        }
    }
    if let Some(s) = start.filter(|s| *s < d.len()) {
        units.push(&d[s..]);
    }
    units
}

/// One encoded picture as MP4 stores it, and whether it's a keyframe. Fills in `params` the first time they're seen.
pub fn to_mp4(raw: &[u8], codec: Codec, params: &mut Params) -> (Vec<u8>, bool) {
    if codec == Codec::Av1 {
        return crate::av1::to_mp4(raw, &mut params.sps);
    }
    let mut out = Vec::with_capacity(raw.len() + 16);
    let mut key = false;
    for nal in split(raw).into_iter().filter(|n| !n.is_empty()) {
        let slot = match codec {
            Codec::H264 => match nal[0] & 0x1F {
                7 => Some(&mut params.sps),
                8 => Some(&mut params.pps),
                9 => continue,
                t => {
                    key |= t == 5;
                    None
                }
            },
            _ => match (nal[0] >> 1) & 0x3F {
                32 => Some(&mut params.vps),
                33 => Some(&mut params.sps),
                34 => Some(&mut params.pps),
                35 => continue,
                t => {
                    key |= (16..=21).contains(&t);
                    None
                }
            },
        };
        match slot {
            Some(s) if s.is_empty() => *s = nal.to_vec(),
            Some(_) => {}
            None => {
                out.extend_from_slice(&(nal.len() as u32).to_be_bytes());
                out.extend_from_slice(nal);
            }
        }
    }
    (out, key)
}

/// Without the escape bytes, for reading fields out of a parameter set.
pub fn unescape(nal: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(nal.len());
    let mut zeros = 0;
    for &b in nal {
        if zeros >= 2 && b == 3 {
            zeros = 0;
            continue;
        }
        out.push(b);
        zeros = if b == 0 { zeros + 1 } else { 0 };
    }
    out
}

pub struct Frame {
    pub pts: i64,
    pub key: bool,
    pub data: Vec<u8>,
    pub config: Arc<VideoConfig>,
}

/// Puts captured sound on one unbroken timeline. Windows sends nothing while the PC is silent, so gaps are filled.
#[derive(Default)]
pub struct Timeline {
    origin: Option<i64>,
    /// Stereo frames handed out so far.
    done: i64,
    pending: Vec<f32>,
}

impl Timeline {
    /// Smaller differences than this are jitter in the timestamps, not a gap.
    const SLACK: i64 = RATE / 50;
    /// The most silence added at once. After hours of sleep the clock is far ahead, and all of it wouldn't fit in memory.
    const MOST: i64 = RATE * 10;

    pub fn origin(&self) -> Option<i64> {
        self.origin
    }

    fn end(&self) -> i64 {
        self.done + (self.pending.len() / CHANNELS) as i64
    }

    pub fn add(&mut self, pts: i64, samples: &[f32]) {
        let origin = *self.origin.get_or_insert(pts);
        let at = (pts - origin) * RATE / SECOND;
        let gap = at - self.end();
        let mut skip = 0;
        if gap > Self::SLACK {
            self.pending.resize(self.pending.len() + gap.min(Self::MOST) as usize * CHANNELS, 0.0);
            if gap > Self::MOST {
                return;
            }
        } else if gap < -Self::SLACK {
            skip = (-gap as usize * CHANNELS).min(samples.len());
        }
        self.pending.extend_from_slice(&samples[skip..]);
    }

    /// Fills up with silence to `now`, less a margin for sound that's still on its way.
    pub fn fill(&mut self, now: i64) {
        let origin = *self.origin.get_or_insert(now);
        let missing = (now - SECOND / 2 - origin) * RATE / SECOND - self.end();
        if missing > 0 {
            self.pending.resize(self.pending.len() + missing.min(Self::MOST) as usize * CHANNELS, 0.0);
        }
    }

    /// Whole AAC frames of sound that are ready to encode.
    pub fn take(&mut self) -> Vec<f32> {
        let frames = self.pending.len() / CHANNELS / AAC_FRAME as usize * AAC_FRAME as usize;
        self.done += frames as i64;
        let rest = self.pending.split_off(frames * CHANNELS);
        std::mem::replace(&mut self.pending, rest)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_both_stream_kinds() {
        let mut p = Params::default();
        let annex = [0, 0, 0, 1, 0x67, 1, 2, 0, 0, 1, 0x68, 3, 0, 0, 1, 0x65, 9, 9, 0, 0, 1, 0x09, 0x10];
        let (data, key) = to_mp4(&annex, Codec::H264, &mut p);
        assert!(key);
        assert_eq!(data, [0, 0, 0, 3, 0x65, 9, 9]);
        assert_eq!((p.sps.as_slice(), p.pps.as_slice()), (&[0x67, 1, 2][..], &[0x68, 3][..]));
        assert_eq!(to_mp4(&data, Codec::H264, &mut p), (data.clone(), true));
        assert_eq!(to_mp4(&[0, 0, 0, 200, 1], Codec::H264, &mut p).0, Vec::<u8>::new());
    }

    #[test]
    fn sound_gaps_become_silence_and_overlaps_are_dropped() {
        let mut t = Timeline::default();
        let block = vec![0.5; 480 * CHANNELS];
        t.add(0, &block);
        t.add(SECOND, &block);
        assert_eq!(t.end(), RATE + 480);
        t.add(SECOND, &block);
        assert_eq!(t.end(), RATE + 480 * 2, "10 ms of jitter is kept");
        t.add(SECOND / 2, &block);
        assert_eq!(t.end(), RATE + 480 * 2, "old sound is dropped");
        t.fill(SECOND * 3);
        assert_eq!(t.end(), RATE * 5 / 2);
        let taken = t.take();
        assert_eq!(taken.len() / CHANNELS % 1024, 0);
        assert_eq!(t.end(), RATE * 5 / 2);
        assert_eq!(taken[..960], block[..]);
        assert_eq!(taken[960], 0.0);
    }

    #[test]
    fn sound_catches_up_after_sleep_a_piece_at_a_time() {
        let mut t = Timeline::default();
        let block = vec![0.5; 480 * CHANNELS];
        t.add(0, &block);
        let morning = SECOND * 8 * 3600;
        t.add(morning, &block);
        assert_eq!(t.end(), 480 + Timeline::MOST);
        while t.end() < (morning - SECOND / 2) / SECOND * RATE {
            t.fill(morning);
            assert!(t.take().len() <= (Timeline::MOST as usize * 2 + 2048) * CHANNELS);
        }
        t.add(morning, &block);
        assert_eq!(t.end(), morning / SECOND * RATE + 480, "back in step with the clock");
    }
}
