//! Puts an MKV's video and sound in an MP4 without encoding them again, so it's quick and looks the same.
use crate::{
    media::{AAC_CONFIG, AAC_FRAME, Codec, RATE, VideoConfig},
    mp4::{Sound, VIDEO_SCALE, Writer, read_setup},
};
use anyhow::{Context, Result, bail, ensure};
use std::{
    fs::File,
    io::{Read, Seek, SeekFrom},
    path::{Path, PathBuf},
};

/// Where a frame is, its size, when it's shown in nanoseconds, and whether it's a keyframe.
type Frame = (u64, usize, i64, bool);

#[derive(Default)]
struct Track {
    number: u64,
    video: bool,
    codec: String,
    name: String,
    setup: Vec<u8>,
    width: u32,
    height: u32,
    /// How much the decoder makes before the real sound, in nanoseconds.
    early: i64,
    /// Bytes left out at the start of every frame.
    stripped: Vec<u8>,
    unreadable: bool,
    frames: Vec<Frame>,
}

/// A number that says itself how many bytes it has. With `mark`, that part stays in, as element names have it.
fn number(b: &[u8], p: &mut usize, mark: bool) -> Option<u64> {
    let first = *b.get(*p).filter(|b| **b != 0)?;
    let n = first.leading_zeros() as usize + 1;
    let all = b.get(*p..*p + n)?;
    let first = if mark { first as u64 } else { first as u64 & ((1 << (8 - n)) - 1) };
    *p += n;
    Some(all[1..].iter().fold(first, |v, x| v << 8 | *x as u64))
}

/// None at the end of the data, and Some(None) when the element doesn't say how long it is.
fn length(b: &[u8], p: &mut usize) -> Option<Option<u64>> {
    let at = *p;
    let n = number(b, p, false)?;
    Some((n != (1 << (7 * (*p - at))) - 1).then_some(n))
}

fn value(b: &[u8]) -> u64 {
    b.iter().take(8).fold(0, |v, x| v << 8 | *x as u64)
}

fn text(b: &[u8]) -> String {
    String::from_utf8_lossy(b).trim_end_matches('\0').into()
}

fn read_track(t: &mut Track, b: &[u8]) {
    let mut p = 0;
    while let Some(id) = number(b, &mut p, true) {
        let Some(Some(size)) = length(b, &mut p) else { return };
        let Some(body) = usize::try_from(size).ok().and_then(|s| b.get(p..p.checked_add(s)?)) else { return };
        p += body.len();
        match id {
            0xD7 => t.number = value(body),
            0x83 => t.video = value(body) == 1,
            0x86 => t.codec = text(body),
            0x63A2 => t.setup = body.into(),
            0x536E => t.name = text(body),
            0xB0 => t.width = value(body) as u32,
            0xBA => t.height = value(body) as u32,
            0x56AA => t.early = value(body) as i64,
            // Compressed by zlib unless it says otherwise. Only the start of each frame can be, and that's readable.
            0x5034 => {
                t.unreadable = true;
                read_track(t, body);
            }
            0x4254 => t.unreadable = value(body) != 3,
            0x4255 => t.stripped = body.into(),
            0x5035 => t.unreadable = true,
            0xE0 | 0x6D80 | 0x6240 => read_track(t, body),
            _ => {}
        }
    }
}

/// The sizes of the frames in one block, which can have several laced together.
fn laced(b: &[u8], p: &mut usize, kind: u8, whole: u64) -> Option<Vec<u64>> {
    let mut sizes: Vec<u64> = Vec::new();
    if kind != 0 {
        let more = *b.get(*p)? as u64;
        *p += 1;
        for k in 0..more {
            sizes.push(match kind {
                2 => {
                    let mut size = 0;
                    loop {
                        let x = *b.get(*p)?;
                        *p += 1;
                        size += x as u64;
                        if x < 255 {
                            break size;
                        }
                    }
                }
                6 => {
                    let at = *p;
                    let v = number(b, p, false)?;
                    if k == 0 { v } else { (sizes.last()? + v).checked_sub((1 << (7 * (*p - at) - 1)) - 1)? }
                }
                _ => (whole.checked_sub(*p as u64)?) / (more + 1),
            });
        }
    }
    let used = sizes.iter().try_fold(*p as u64, |a, s| a.checked_add(*s))?;
    sizes.push(whole.checked_sub(used)?);
    Some(sizes)
}

fn read(file: &mut File, at: u64, size: u64) -> Result<Vec<u8>> {
    let mut data = Vec::new();
    file.seek(SeekFrom::Start(at))?;
    file.take(size).read_to_end(&mut data)?;
    Ok(data)
}

/// One that was cut off by a crash or a full drive has all it got to.
fn tracks(file: &mut File) -> Result<Vec<Track>> {
    let end = file.metadata()?.len();
    let (mut at, mut scale, mut cluster) = (0, 1_000_000, 0);
    let mut all: Vec<Track> = Vec::new();
    // The track and number of frames of the block before, for what follows about it.
    let mut last: Option<(usize, usize)> = None;
    while at < end {
        let head = read(file, at, 16)?;
        let mut p = 0;
        let (Some(id), Some(size)) = (number(&head, &mut p, true), length(&head, &mut p)) else { break };
        ensure!(at > 0 || id == 0x1A45DFA3, "This isn't an MKV file.");
        let start = at + p as u64;
        // The big parts are walked straight through, so it doesn't matter when one has no size or ends early.
        if [0x18538067, 0x1549A966, 0x1654AE6B, 0x1F43B675, 0xA0].contains(&id) {
            at = start;
            continue;
        }
        let Some(next) = size.and_then(|s| start.checked_add(s)).filter(|n| *n <= end) else { break };
        match id {
            0x2AD7B1 => scale = value(&read(file, start, (next - start).min(8))?) as i64,
            0xE7 => cluster = value(&read(file, start, (next - start).min(8))?) as i64,
            0xAE => {
                ensure!(next - start < 10_000_000, "The file is damaged.");
                let mut t = Track::default();
                read_track(&mut t, &read(file, start, next - start)?);
                all.push(t);
            }
            0xA3 | 0xA1 => {
                let b = read(file, start, (next - start).min(4096))?;
                let mut p = 0;
                last = None;
                if let Some(n) = number(&b, &mut p, false)
                    && let Some(i) = all.iter().position(|t| t.number == n)
                    && let Some(&[a, c, flags]) = b.get(p..p + 3).and_then(|x| x.first_chunk())
                {
                    p += 3;
                    let time = (cluster + i16::from_be_bytes([a, c]) as i64).checked_mul(scale).context("The file is damaged.")?;
                    let sizes = laced(&b, &mut p, flags & 6, next - start).unwrap_or_default();
                    let mut offset = start + p as u64;
                    for s in &sizes {
                        all[i].frames.push((offset, *s as usize, time, id == 0xA1 || flags & 0x80 != 0));
                        offset += s;
                    }
                    last = Some((i, sizes.len()));
                }
            }
            // The block before this needs another one.
            0xFB => {
                if let Some((i, n)) = last {
                    all[i].frames.iter_mut().rev().take(n).for_each(|f| f.3 = false);
                }
            }
            _ => {}
        }
        at = next;
    }
    Ok(all)
}

/// An MKV only says when each frame is shown. They're decoded at the same times in order, early enough that none is shown before it.
fn decode_times(shown: &[i64]) -> Vec<i64> {
    let mut sorted = shown.to_vec();
    sorted.sort();
    let early = sorted.iter().zip(shown).map(|(d, s)| d - s).max().unwrap_or(0);
    sorted.iter().map(|t| t - early).collect()
}

/// "clip.mp4" in the folder, or "clip 2.mp4" when that's taken.
pub fn output(source: &Path, folder: &Path) -> PathBuf {
    let name = source.file_stem().unwrap_or_default().to_string_lossy();
    let names = std::iter::once(format!("{name}.mp4")).chain((2..).map(|n| format!("{name} {n}.mp4")));
    names.map(|n| folder.join(n)).find(|p| !p.exists()).unwrap()
}

pub fn convert(source: &Path, path: &Path) -> Result<()> {
    let mut file = File::open(source).with_context(|| format!("Couldn't open {}", source.display()))?;
    let all = tracks(&mut file)?;
    let video = all.iter().find(|t| t.video && !t.frames.is_empty()).context("This file has no video.")?;
    let sounds: Vec<_> = all.iter().filter(|t| t.codec.starts_with("A_") && !t.frames.is_empty()).collect();
    ensure!(!video.unreadable && !sounds.iter().any(|t| t.unreadable), "This file is compressed or encrypted in a way that can't be read.");
    // shortcut: only the sound OBS records by default. Others would have to be decoded and encoded again.
    if let Some(t) = sounds.iter().find(|t| !t.codec.starts_with("A_AAC") || !t.setup.starts_with(&AAC_CONFIG)) {
        bail!("Its sound is {}. Only 48 kHz stereo AAC can go in the MP4.", t.codec.trim_start_matches("A_"));
    }
    let codec = match video.codec.as_str() {
        "V_MPEG4/ISO/AVC" => Codec::H264,
        "V_MPEGH/ISO/HEVC" => Codec::Hevc,
        "V_AV1" => Codec::Av1,
        other => bail!("Its video is {}. Only H.264, HEVC and AV1 can go in the MP4.", other.trim_start_matches("V_")),
    };
    let shown: Vec<i64> = video.frames.iter().map(|f| f.2).collect();
    let decode = decode_times(&shown);
    let start = *shown.iter().min().unwrap();
    let length = (decode[decode.len() - 1] - decode[0]) as f64 / 1e9;
    let fps = ((shown.len() - 1) as f64 / length.max(0.001)).round().clamp(1.0, 360.0) as u32;
    let config = VideoConfig::new(codec, video.width, video.height, fps);
    *config.params.lock().unwrap() = read_setup(&video.setup, codec)?;

    let ticks = |t: i64| (t as f64 * VIDEO_SCALE as f64 / 1e9).round() as i64;
    let samples = |t: i64| (t as f64 * RATE as f64 / 1e9).round() as i64;
    let mut w = Writer::create(path)?;
    let track = w.add_video(&config);
    // When it's needed, and which track, stored frame, decoding time and how much later it's shown.
    let mut plan = Vec::new();
    for ((f, d), s) in video.frames.iter().zip(&decode).zip(&shown) {
        plan.push((d - decode[0], track, video, f, ticks(d - decode[0]), ticks(s - start) - ticks(d - decode[0])));
    }
    for t in sounds {
        // Counted in samples: an MKV's own times are rounded to a millisecond, which would leave tiny gaps.
        let mut times: Vec<i64> = Vec::new();
        for f in &t.frames {
            let own = samples(f.2 - t.early);
            let next = times.last().map_or(own, |l| l + AAC_FRAME);
            times.push(if own - next >= RATE / 10 { own } else { next });
        }
        let lead = samples(start) - times[0];
        let id = w.add_sound(&t.name, Sound { skip: lead.max(0), delay: (-lead).max(0) });
        plan.extend(t.frames.iter().zip(&times).map(|(f, at)| ((at - times[0]) * 1_000_000_000 / RATE, id, t, f, at - times[0], 0)));
    }
    plan.sort_by_key(|p| p.0);
    for (_, track, from, frame, time, late) in plan {
        let data = [from.stripped.clone(), read(&mut file, frame.0, frame.1 as u64)?].concat();
        w.write_late(track, &data, time, late, frame.3)?;
    }
    w.finish()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mp4::{Clip, tests::sample};
    use std::process::Command;

    fn ff(program: &str, args: &[&str]) -> String {
        let out = Command::new(program).args(args).output().expect("ffmpeg is needed for this test");
        assert!(out.status.success() && out.stderr.is_empty(), "{}", String::from_utf8_lossy(&out.stderr));
        String::from_utf8(out.stdout).unwrap()
    }

    /// The times and a checksum of every picture, in the order they're shown.
    fn pictures(path: &str, from: &str) -> Vec<String> {
        let all = ff("ffmpeg", &["-v", "error", "-ss", from, "-i", path, "-map", "0:v", "-f", "framemd5", "-"]);
        all.lines().filter(|l| !l.starts_with('#')).map(|l| l.rsplit(',').next().unwrap().trim().to_string()).collect()
    }

    #[test]
    fn mkvs_become_mp4s_with_the_same_pictures() {
        let dir = std::env::temp_dir().join(format!("afterimage-test-mkv-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        // Frames that depend on later ones, as most encoders make them.
        let sources = [("libx264", "-bf"), ("libx265", "-bf")];
        for (i, (lib, b)) in sources.into_iter().enumerate() {
            let (mkv, mp4, cut) = (dir.join(format!("{i}.mkv")), dir.join(format!("{i}.mp4")), dir.join(format!("{i} cut.mp4")));
            let input = ["-v", "error", "-y", "-f", "lavfi", "-i", "testsrc2=s=320x180:r=60:d=4", "-f", "lavfi", "-i", "sine=440:r=48000:d=4"];
            let how = ["-pix_fmt", "yuv420p", "-c:v", lib, b, "3", "-g", "60", "-x265-params", "log-level=none:open-gop=0", "-ac", "2", "-c:a", "aac"];
            let how = if i == 0 { [&how[..8], &how[10..]].concat() } else { how.to_vec() };
            ff("ffmpeg", &[&input[..], &how, &[mkv.to_str().unwrap()]].concat());
            convert(&mkv, &mp4).unwrap();
            let (m, p) = (mkv.to_str().unwrap(), mp4.to_str().unwrap());
            let (before, after) = (pictures(m, "0"), pictures(p, "0"));
            assert!(before == after, "{} pictures became {}", before.len(), after.len());
            let mut c = Clip::open(&mp4).unwrap();
            assert_eq!((c.frames(), c.config().fps, c.sounds().len()), (240, 60, 1));
            assert!(c.times().windows(2).all(|t| (t[1] - t[0] - 1.0 / 60.0).abs() < 0.002) && c.times()[0] == 0.0, "{:?}", &c.times()[..5]);
            c.trim(1.5, 3.0, &cut).unwrap();
            // It begins at the keyframe before, and every picture is one of the original's.
            let (part, whole) = (pictures(cut.to_str().unwrap(), "0"), pictures(m, "0"));
            assert!((119..=124).contains(&part.len()), "{}", part.len());
            assert!(part[..120] == whole[60..180], "the part has other pictures");
        }
        let broken = dir.join("broken.mkv");
        let whole = std::fs::read(dir.join("0.mkv")).unwrap();
        std::fs::write(&broken, &whole[..whole.len() * 2 / 3]).unwrap();
        convert(&broken, &dir.join("saved.mp4")).unwrap();
        assert!(Clip::open(&dir.join("saved.mp4")).unwrap().frames() > 60, "what a cut-off recording has is kept");
        for n in (0..400).step_by(7).chain([whole.len() / 3]) {
            let mut bad = whole.clone();
            bad[n] ^= 0xFF;
            std::fs::write(&broken, &bad).unwrap();
            let _ = convert(&broken, &dir.join("maybe.mp4"));
        }
        let mp4 = dir.join("clip.mp4");
        sample(&mp4, Codec::H264);
        assert!(convert(&mp4, &dir.join("no.mp4")).is_err() && !dir.join("no.mp4").exists());
        assert_eq!(output(Path::new("/x/clip.mkv"), &dir), dir.join("clip 2.mp4"));
        std::fs::remove_dir_all(dir).unwrap();
    }
}
