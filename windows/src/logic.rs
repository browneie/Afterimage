use crate::{
    blur::Preset,
    clips,
    inputs::Place,
    media::{Codec, Quality},
    online::is_newer,
    settings::{Effort, Layout, Settings, TEAL},
};
use std::{
    path::{Path, PathBuf},
    time::SystemTime,
};

#[derive(Clone, PartialEq, Debug)]
pub struct Item {
    pub path: PathBuf,
    pub name: String,
    pub modified: SystemTime,
    pub bytes: u64,
    pub video: bool,
    pub game: Option<String>,
    pub favorite: bool,
}

/// Which clips the overlay lists.
#[derive(Clone, PartialEq, Debug)]
pub enum Filter {
    All,
    Favorites,
    Game(String),
}

impl Filter {
    pub fn shows(&self, i: &Item) -> bool {
        match self {
            Self::All => true,
            Self::Favorites => i.favorite,
            Self::Game(g) => i.game.as_ref() == Some(g),
        }
    }
}

/// The games there are clips of, the ones with the newest clips first.
pub fn games(items: &[Item]) -> Vec<String> {
    let mut games: Vec<String> = Vec::new();
    for g in items.iter().filter_map(|i| i.game.as_ref()) {
        if !games.contains(g) {
            games.push(g.clone());
        }
    }
    games
}

/// The clips and screenshots in the clips folder and the ones made in it, newest first.
pub fn list_clips(folder: &Path) -> std::io::Result<Vec<Item>> {
    let mut items = Vec::new();
    let folders = clips::folders(folder)?;
    for file in folders.iter().flat_map(std::fs::read_dir).flatten() {
        let path = file?.path();
        let video = match path.extension().and_then(|e| e.to_str()).map(str::to_lowercase).as_deref() {
            Some("mp4") => true,
            Some("png") => false,
            _ => continue,
        };
        // One that was moved away meanwhile isn't a reason to show none.
        let Ok(m) = std::fs::metadata(&path) else { continue };
        let name = path.file_stem().unwrap_or_default().to_string_lossy().into_owned();
        items.push(Item { modified: m.modified()?, bytes: m.len(), name, game: clips::note(&path, clips::GAME), favorite: clips::note(&path, clips::FAVORITE).is_some(), path, video });
    }
    items.sort_by(|a, b| (b.modified, &b.name).cmp(&(a.modified, &a.name)));
    Ok(items)
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Format {
    Original,
    H264,
    Hevc,
    /// Enlarged to 4K, which gets a better picture on YouTube.
    Uhd,
    Gif,
    Mp3,
}

pub const GIF_SECONDS: f64 = 20.;

impl Format {
    pub const ALL: [Self; 6] = [Self::Original, Self::H264, Self::Hevc, Self::Uhd, Self::Gif, Self::Mp3];

    pub fn name(self) -> &'static str {
        match self {
            Self::Original => "Original",
            Self::H264 => "H.264",
            Self::Hevc => "HEVC",
            Self::Uhd => "4K",
            Self::Gif => "GIF",
            Self::Mp3 => "MP3",
        }
    }

    pub fn extension(self) -> &'static str {
        match self {
            Self::Gif => "gif",
            Self::Mp3 => "mp3",
            _ => "mp4",
        }
    }

    /// Whether there's a quality to choose.
    pub fn encodes(self) -> bool {
        matches!(self, Self::H264 | Self::Hevc | Self::Uhd)
    }
}

/// How a part of a clip is saved.
#[derive(Clone, PartialEq, Debug)]
pub struct Export {
    pub format: Format,
    /// 0 to 100, where 100 takes as much room as the original.
    pub quality: u32,
    /// How loud each sound track gets, in percent. 0 leaves it out.
    pub sounds: Vec<u32>,
    pub blur: Option<Preset>,
    /// Where to draw the keys that were held, when the clip knows them.
    pub keys: Option<Place>,
}

/// The volume after this one, for a button that goes through them.
pub fn next_volume(now: u32) -> u32 {
    [25, 50, 75, 100, 125, 150, 200].into_iter().find(|v| *v > now).unwrap_or(25)
}

/// Keeps sound that was made louder under the limit: the same up to 0.9, then easing towards 1 instead of being cut off.
pub fn soft_limit(x: f32) -> f32 {
    let a = x.abs();
    if a <= 0.9 { x } else { (0.9 + 0.1 * ((a - 0.9) / 0.1).tanh()).copysign(x) }
}

pub const QUALITY_STEPS: [(u32, &str); 5] = [(25, "Smaller"), (45, "Balanced"), (65, "High"), (85, "Very high"), (100, "Original")];

impl Export {
    /// The preset to blur with, when this has a picture at all.
    pub fn blurs(&self) -> Option<&Preset> {
        self.blur.as_ref().filter(|_| self.format != Format::Mp3)
    }

    /// Where to draw keys, when this is a video.
    pub fn draws(&self) -> Option<Place> {
        self.keys.filter(|_| self.format.extension() == "mp4")
    }

    /// Whether this takes long enough to show how far it is.
    pub fn slow(&self) -> bool {
        self.format != Format::Original || self.blur.is_some() || self.keys.is_some() || self.sounds.iter().any(|v| !matches!(v, 0 | 100))
    }

    pub fn doing(&self) -> String {
        match self.format {
            _ if self.blurs().is_some() => "Blurring".into(),
            Format::Original => "Saving".into(),
            f => format!("Converting to {}", f.name()),
        }
    }

    /// What goes behind the clip's name: "trimmed, HEVC, no sound".
    pub fn label(&self, whole: bool) -> String {
        let video = self.format.extension() == "mp4";
        let silent = video && !self.sounds.is_empty() && self.sounds.iter().all(|v| *v == 0);
        let format = self.format.encodes().then(|| self.format.name());
        let blur = self.blurs().map(|_| "blur");
        let keys = self.draws().map(|_| "keys");
        let trimmed = (!whole || (self.format == Format::Original && blur.is_none() && keys.is_none() && !silent)).then_some("trimmed");
        [trimmed, format, blur, keys, silent.then_some("no sound")].into_iter().flatten().collect::<Vec<_>>().join(", ")
    }
}

/// The clip's shape with a short side of 2160. None when it's that large already.
pub fn uhd_size(width: u32, height: u32) -> Option<(u32, u32)> {
    let small = width.min(height);
    let side = |n: u32| (n as f64 * 1080.0 / small as f64).round() as u32 * 2;
    (small > 0 && small < 2160).then(|| (side(width), side(height)))
}

/// Bits per second for a clip that has `source` now. 100 keeps that, less goes down to 12% of it.
pub fn target_bitrate(source: f64, from: Codec, to: Codec, quality: u32) -> u32 {
    let less = to.needs() / from.needs() * 0.12 * (1.0 / 0.12f64).powf(quality as f64 / 100.0);
    (source * if quality >= 100 { 1.0 } else { less }).clamp(300_000.0, 200_000_000.0).round() as u32
}

/// "Replay … (trimmed).mp4" next to the original, or "(trimmed 2)" and so on when that's taken.
pub fn export_path(source: &Path, how: &Export, whole: bool, taken: impl Fn(&Path) -> bool) -> PathBuf {
    let base = source.file_stem().unwrap_or_default().to_string_lossy().into_owned();
    let (label, kind) = (how.label(whole), how.format.extension());
    let name = |n: u32| match (label.as_str(), n) {
        ("", 1) => format!("{base}.{kind}"),
        ("", n) => format!("{base} {n}.{kind}"),
        (l, 1) => format!("{base} ({l}).{kind}"),
        (l, n) => format!("{base} ({l} {n}).{kind}"),
    };
    (1..).map(|n| source.with_file_name(name(n))).find(|p| !taken(p)).unwrap()
}

/// `part` with one end moved: inside the clip, and never shorter than a fifth of a second.
pub fn move_trim(part: (f64, f64), start: bool, to: f64, length: f64) -> (f64, f64) {
    let gap = (length / 10.0).min(0.2);
    if start { (to.min(part.1 - gap).max(0.0), part.1) } else { (part.0, to.max(part.0 + gap).min(length)) }
}

/// The moment at `x` on a bar this wide.
pub fn time_at(x: f32, width: f32, length: f64) -> f64 {
    if width <= 0.0 { 0.0 } else { (x / width).clamp(0.0, 1.0) as f64 * length }
}

/// Where the bar shows a moment.
pub fn x_at(time: f64, width: f32, length: f64) -> f32 {
    if length <= 0.0 { 0.0 } else { (time / length).clamp(0.0, 1.0) as f32 * width }
}

/// Bookmarks in a clip, in milliseconds from its start. Kept as "start-end,start-end".
pub type Marks = Vec<(i64, i64)>;

pub fn parse_marks(text: &str) -> Marks {
    let one = |p: &str| p.split_once('-').and_then(|(a, b)| Some((a.parse().ok()?, b.parse().ok()?)));
    text.split(',').filter_map(one).filter(|(a, b)| *a >= 0 && b > a).collect()
}

pub fn marks_text(marks: &[(i64, i64)]) -> String {
    marks.iter().map(|(a, b)| format!("{a}-{b}")).collect::<Vec<_>>().join(",")
}

/// What's left of them in a clip cut from `from` to `to` (seconds).
pub fn marks_in(marks: &[(i64, i64)], from: f64, to: f64) -> Marks {
    let (from, to) = ((from * 1000.0) as i64, (to * 1000.0) as i64);
    marks.iter().map(|(a, b)| ((*a).max(from) - from, (*b).min(to) - from)).filter(|(a, b)| a < b).collect()
}

/// The bookmark at `time`, or within `reach` seconds of it. Where they overlap, the one that starts closest.
pub fn mark_at(marks: &[(i64, i64)], time: f64, reach: f64) -> Option<usize> {
    let near = |m: &(i64, i64)| m.0 as f64 / 1000.0 - reach <= time && time <= m.1 as f64 / 1000.0 + reach;
    let away = |i: &usize| (marks[*i].0 as f64 / 1000.0 - time).abs();
    (0..marks.len()).filter(|i| near(&marks[*i])).min_by(|a, b| away(a).total_cmp(&away(b)))
}

/// Where a click goes: to the start of a bookmark within `reach`, as they're thin in a long clip.
pub fn snap(marks: &[(i64, i64)], time: f64, reach: f64) -> f64 {
    let starts = marks.iter().map(|m| m.0 as f64 / 1000.0).filter(|s| (s - time).abs() <= reach);
    starts.min_by(|a, b| (a - time).abs().total_cmp(&(b - time).abs())).unwrap_or(time)
}

/// The seconds the bar shows while a bookmark is changed: itself and as much on both sides, or its handles would be too thin to grab.
pub fn around(mark: (i64, i64), length: f64) -> (f64, f64) {
    let (from, to) = (mark.0 as f64 / 1000.0, mark.1 as f64 / 1000.0);
    let more = (to - from).max(30.0);
    ((from - more).max(0.0), (to + more).min(length).max(to))
}

/// The frame that's on screen at `position`, from when each one is first shown. The file and the player round times differently.
pub fn frame_at(position: f64, times: &[f64]) -> usize {
    times.partition_point(|t| *t <= position + 1e-4).saturating_sub(1)
}

/// One frame on or back, aimed at the middle of that frame so rounding can't land on its neighbour. None at the ends.
/// Frames aren't evenly spaced: a 60 fps clip of a 75 Hz screen has some that stay twice as long as others.
pub fn step(position: f64, forward: bool, times: &[f64], length: f64) -> Option<f64> {
    let now = frame_at(position, times);
    let to = if forward { now + 1 } else { now.checked_sub(1)? };
    let from = *times.get(to)?;
    Some((from + times.get(to + 1).copied().unwrap_or(length.max(from))) / 2.0)
}

/// Where a step ended up against the frame it was meant for. Windows goes back too far in clips with uneven frames.
pub fn landed(picture: f64, wanted: f64, times: &[f64]) -> std::cmp::Ordering {
    frame_at(picture, times).cmp(&frame_at(wanted, times))
}

/// Whether the choices fit next to each other, at 12 pt in a fixed-width font.
pub fn fits_as_segments(labels: &[&str], width: f32) -> bool {
    labels.iter().map(|l| l.chars().count() as f32 * 7.4 + 23.0).sum::<f32>() <= width
}

/// Where a key takes the highlight in an open list of `count` rows. None for keys that don't move it.
pub fn move_in_list(at: usize, key: &str, count: usize) -> Option<usize> {
    let last = count.saturating_sub(1);
    match key {
        "up" => Some(at.saturating_sub(1)),
        "down" => Some((at + 1).min(last)),
        "home" | "pageup" => Some(0),
        "end" | "pagedown" => Some(last),
        _ => None,
    }
}

const LENGTHS: [i64; 7] = [15, 30, 60, 120, 300, 600, 1200];
const RATES: [u32; 6] = [30, 60, 120, 144, 240, 360];
const BITRATES: [u32; 9] = [0, 5, 10, 20, 30, 50, 80, 120, 150];
const CODECS: [Codec; 3] = [Codec::H264, Codec::Hevc, Codec::Av1];
const EFFORTS: [Effort; 3] = [Effort::Best, Effort::Balanced, Effort::Fastest];
const HEIGHTS: [u32; 4] = [0, 1440, 1080, 720];
const QUALITIES: [Quality; 4] = [Quality::Medium, Quality::High, Quality::VeryHigh, Quality::Ultra];
const DAYS: [u32; 7] = [0, 1, 3, 7, 14, 30, 90];

/// A setting with a fixed set of values.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Choice {
    Length,
    Rate,
    Codec,
    Height,
    Quality,
    Bitrate,
    Effort,
    Keep,
    Layout,
    Accent,
    Dim,
}

const ACCENTS: [u32; 8] = [TEAL, 0x3DDC84, 0x76B900, 0x4DA3FF, 0xA78BFA, 0xFFB454, 0xFF6B9D, 0xF2F2F2];
const DIMS: [u32; 5] = [0, 20, 40, 55, 75];

/// How loud a clip's sounds are to begin with. An app's own track is left out while everything together is there too, or it'd be heard twice.
pub fn usual_sounds<'a>(names: impl Iterator<Item = &'a str> + Clone) -> Vec<u32> {
    let together = names.clone().any(|n| n == "System");
    names.map(|n| if together && !["System", "Microphone"].contains(&n) { 0 } else { 100 }).collect()
}

/// "1 clip", "3 clips".
pub fn count(n: usize, what: &str) -> String {
    format!("{n} {what}{}", if n == 1 { "" } else { "s" })
}

/// "#3CC4B4" or "3cc4b4" as a colour.
pub fn parse_color(text: &str) -> Option<u32> {
    let hex = text.trim().trim_start_matches('#');
    if hex.len() == 6 && hex.bytes().all(|b| b.is_ascii_hexdigit()) { u32::from_str_radix(hex, 16).ok() } else { None }
}

/// What the changelog says about the versions after `seen`, up to `current`, newest first. Without the lines that are only about the Mac.
pub fn news(changelog: &str, seen: &str, current: &str) -> Vec<(String, Vec<String>)> {
    let changelog = changelog.replace('\r', "");
    let one = |section: &str| {
        let version = section.split([' ', '\n']).next().filter(|v| v.starts_with(|c: char| c.is_ascii_digit()))?;
        if is_newer(version, current) || !is_newer(version, seen) {
            return None;
        }
        let lines = section.lines().filter_map(|l| l.strip_prefix("- ")).filter(|l| !l.starts_with("Mac: "));
        let lines: Vec<_> = lines.map(|l| l.trim_start_matches("Windows: ").replace("**", "").replace('`', "")).collect();
        (!lines.is_empty()).then(|| (version.to_string(), lines))
    };
    changelog.split("\n## ").skip(1).filter_map(one).collect()
}

impl Choice {
    pub const ALL: [Self; 11] =
        [Self::Length, Self::Rate, Self::Codec, Self::Height, Self::Quality, Self::Bitrate, Self::Effort, Self::Keep, Self::Layout, Self::Accent, Self::Dim];

    pub fn title(self) -> &'static str {
        match self {
            Self::Length => "Replay length",
            Self::Rate => "Frame rate",
            Self::Codec => "Codec",
            Self::Height => "Resolution",
            Self::Quality => "Quality",
            Self::Bitrate => "Bitrate",
            Self::Effort => "Encoder",
            Self::Keep => "Delete old clips",
            Self::Layout => "Layout",
            Self::Accent => "Colour",
            Self::Dim => "Darken what's behind",
        }
    }

    pub fn labels(self) -> &'static [&'static str] {
        match self {
            Self::Length => &["15 s", "30 s", "1 min", "2 min", "5 min", "10 min", "20 min"],
            Self::Rate => &["30", "60", "120", "144", "240", "360"],
            Self::Codec => &["H.264", "HEVC", "AV1"],
            Self::Height => &["Screen's own", "1440p", "1080p", "720p"],
            Self::Quality => &["Medium", "High", "Very high", "Ultra"],
            Self::Bitrate => &["From the quality", "5 Mbps", "10 Mbps", "20 Mbps", "30 Mbps", "50 Mbps", "80 Mbps", "120 Mbps", "150 Mbps"],
            Self::Effort => &["Best quality", "Balanced", "Fastest"],
            Self::Keep => &["Never", "After 1 day", "After 3 days", "After a week", "After 2 weeks", "After a month", "After 3 months"],
            Self::Layout => &["Split", "Console", "Sidebar", "Classic", "Text"],
            Self::Accent => &["Teal", "Green", "Classic green", "Sky", "Violet", "Amber", "Rose", "White"],
            Self::Dim => &["Not at all", "A little", "Some", "Usual", "A lot"],
        }
    }

    /// None when the settings file has a value that isn't offered here.
    pub fn picked(self, s: &Settings) -> Option<usize> {
        match self {
            Self::Length => LENGTHS.iter().position(|v| *v == s.replay_seconds),
            Self::Rate => RATES.iter().position(|v| *v == s.fps),
            Self::Codec => CODECS.iter().position(|v| *v == s.codec),
            Self::Height => HEIGHTS.iter().position(|v| *v == s.max_height),
            Self::Quality => QUALITIES.iter().position(|v| *v == s.quality),
            Self::Bitrate => BITRATES.iter().position(|v| *v == s.bitrate),
            Self::Effort => EFFORTS.iter().position(|v| *v == s.effort),
            Self::Keep => DAYS.iter().position(|v| *v == s.keep_days),
            Self::Layout => Layout::ALL.iter().position(|v| *v == s.layout),
            Self::Accent => ACCENTS.iter().position(|v| *v == s.accent),
            Self::Dim => DIMS.iter().position(|v| *v == s.dim),
        }
    }

    pub fn pick(self, s: &mut Settings, i: usize) {
        match self {
            Self::Length => s.replay_seconds = LENGTHS[i],
            Self::Rate => s.fps = RATES[i],
            Self::Codec => s.codec = CODECS[i],
            Self::Height => s.max_height = HEIGHTS[i],
            Self::Quality => s.quality = QUALITIES[i],
            Self::Bitrate => s.bitrate = BITRATES[i],
            Self::Effort => s.effort = EFFORTS[i],
            Self::Keep => s.keep_days = DAYS[i],
            Self::Layout => s.layout = Layout::ALL[i],
            Self::Accent => s.accent = ACCENTS[i],
            Self::Dim => s.dim = DIMS[i],
        }
    }
}

/// How large a clip is drawn in the room there is, in its own shape within a sane range.
pub fn picture_height(width: f32, clip: Option<(u32, u32)>, room: f32) -> f32 {
    let (w, h) = clip.filter(|c| c.0 > 0 && c.1 > 0).unwrap_or((16, 9));
    let own = width * h as f32 / w as f32;
    own.max(width * 9.0 / 21.0).min(width * 0.75).min(room).max(190.0)
}

pub fn ago(seconds: u64) -> String {
    match seconds {
        0..60 => "Just now".into(),
        60..3600 => format!("{}m ago", seconds / 60),
        3600..86_400 => format!("{}h ago", seconds / 3600),
        _ => format!("{}d ago", seconds / 86_400),
    }
}

pub fn size(bytes: u64) -> String {
    let b = bytes as f64;
    match bytes {
        0..1_000_000 => format!("{:.0} KB", b / 1e3),
        1_000_000..1_000_000_000 => format!("{:.1} MB", b / 1e6),
        _ => format!("{:.2} GB", b / 1e9),
    }
}

/// Average, 99th percentile and worst.
pub fn spread(mut values: Vec<f64>) -> Option<(f64, f64, f64)> {
    values.sort_by(f64::total_cmp);
    let worst = *values.last()?;
    let at = (values.len() as f64 * 0.99).ceil() as usize - 1;
    Some((values.iter().sum::<f64>() / values.len() as f64, values[at], worst))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn a_step_that_went_too_far_is_noticed() {
        use std::cmp::Ordering::*;
        let times = [0.0, 0.0133, 0.04, 0.0533, 0.0667, 0.0933];
        let wanted = step(0.0933, false, &times, 0.12).unwrap();
        assert_eq!([0.04, 0.0667, 0.0933].map(|t| landed(t, wanted, &times)), [Less, Equal, Greater]);
    }

    #[test]
    fn clips_are_listed_newest_first() {
        let folder = std::env::temp_dir().join(format!("clips-{}", std::process::id()));
        std::fs::create_dir_all(folder.join("folder.d")).unwrap();
        let day = SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000);
        for (name, age) in [("old.mp4", 0), ("new.MP4", 20), ("shot.png", 10), ("half.part", 30), ("notes.txt", 40)] {
            let f = std::fs::File::create(folder.join(name)).unwrap();
            f.set_modified(day + Duration::from_secs(age)).unwrap();
        }
        let list = list_clips(&folder).unwrap();
        let names: Vec<_> = list.iter().map(|i| (i.name.as_str(), i.video)).collect();
        std::fs::remove_dir_all(&folder).unwrap();
        assert_eq!(names, [("new", true), ("shot", false), ("old", true)]);
        assert!(list_clips(&folder).is_err());
    }

    #[test]
    fn clips_are_filtered_by_game_and_favorites() {
        let item = |game: Option<&str>, favorite| Item {
            path: "a.mp4".into(),
            name: "a".into(),
            modified: SystemTime::UNIX_EPOCH,
            bytes: 0,
            video: true,
            game: game.map(Into::into),
            favorite,
        };
        let items = [item(Some("Roblox"), false), item(None, true), item(Some("Minecraft"), true), item(Some("Roblox"), false)];
        assert_eq!(games(&items), ["Roblox", "Minecraft"]);
        let shown = |f: Filter| items.iter().filter(|i| f.shows(i)).count();
        assert_eq!((shown(Filter::All), shown(Filter::Favorites), shown(Filter::Game("Roblox".into()))), (4, 2, 2));
    }

    #[test]
    fn trimmed_names_never_overwrite() {
        let source = Path::new("clips").join("Replay 1.2.mp4");
        let how = Export { format: Format::Original, quality: 65, sounds: vec![100], blur: None, keys: None };
        let free = export_path(&source, &how, true, |_| false);
        assert_eq!(free, Path::new("clips").join("Replay 1.2 (trimmed).mp4"));
        let third = export_path(&source, &how, true, |p| !p.to_string_lossy().contains("3)"));
        assert_eq!(third, Path::new("clips").join("Replay 1.2 (trimmed 3).mp4"));
        let gif = |n| export_path(&source, &Export { format: Format::Gif, ..how.clone() }, true, |p| n > 1 && !p.to_string_lossy().contains(" 2."));
        assert_eq!((gif(1), gif(2)), (Path::new("clips").join("Replay 1.2.gif"), Path::new("clips").join("Replay 1.2 2.gif")));
    }

    #[test]
    fn exports_say_what_they_are() {
        let e = |format, sounds: &[u32]| Export { format, quality: 65, sounds: sounds.into(), blur: None, keys: None };
        assert_eq!(e(Format::Original, &[100]).label(true), "trimmed");
        assert_eq!(e(Format::Hevc, &[100, 0]).label(true), "HEVC");
        assert_eq!(e(Format::Uhd, &[0, 0]).label(false), "trimmed, 4K, no sound");
        assert_eq!(e(Format::H264, &[]).label(false), "trimmed, H.264");
        assert_eq!((e(Format::Gif, &[0]).label(true), e(Format::Mp3, &[100]).label(false)), ("".into(), "trimmed".into()));
        let blurred = Export { blur: Some(Preset::usual().remove(0)), ..e(Format::Original, &[100]) };
        assert_eq!((blurred.label(true), blurred.label(false)), ("blur".into(), "trimmed, blur".into()));
        assert_eq!(Export { format: Format::Mp3, ..blurred }.label(true), "");
        let keys = Export { keys: Some(Place::TopLeft), ..e(Format::Original, &[100]) };
        assert_eq!((keys.label(true), keys.slow(), Export { format: Format::Gif, ..keys.clone() }.draws()), ("keys".into(), true, None));
        assert_eq!((uhd_size(1920, 1080), uhd_size(1080, 1920), uhd_size(3840, 2160)), (Some((3840, 2160)), Some((2160, 3840)), None));
        assert_eq!(uhd_size(1366, 768), Some((3842, 2160)));
    }

    #[test]
    fn apps_arent_heard_twice() {
        assert_eq!(usual_sounds(["System", "Microphone", "Discord"].into_iter()), [100, 100, 0]);
        assert_eq!(usual_sounds(["Minecraft", "Discord"].into_iter()), [100, 100]);
    }

    #[test]
    fn news_is_what_came_since() {
        let log = "# Changelog\n\n## Unreleased\n\n- Later\n\n## 2.8.2 (2026)\n\n- Mac: x\n- Windows: A **bold** `thing`\n\n## 2.8.1\n\n- Mac: only\n\n## 2.8.0\n\n- Old";
        assert_eq!(news(log, "2.8.0", "2.8.2"), [("2.8.2".into(), vec!["A bold thing".into()])]);
        assert_eq!(news(log, "2.7", "2.8.1"), [("2.8.0".into(), vec!["Old".into()])]);
        assert!(news(log, "2.8.2", "2.8.2").is_empty());
        assert_eq!((parse_color("#3CC4b4"), parse_color("+12345"), parse_color("fff")), (Some(TEAL), None, None));
    }

    #[test]
    fn bookmarks() {
        let marks = parse_marks("1000-5000,x,9-3,-1-4,60000-90000");
        assert_eq!(marks, [(1000, 5000), (60000, 90000)]);
        assert_eq!(parse_marks(&marks_text(&marks)), marks);
        assert_eq!(marks_in(&marks, 2.0, 70.0), [(0, 3000), (58000, 68000)]);
        assert!(marks_in(&marks, 10.0, 20.0).is_empty());
        assert_eq!((mark_at(&marks, 3.0, 0.0), mark_at(&marks, 30.0, 5.0), mark_at(&marks, 58.0, 5.0)), (Some(0), None, Some(1)));
        assert_eq!((snap(&marks, 58.0, 5.0), snap(&marks, 30.0, 5.0)), (60.0, 30.0));
        assert_eq!((around(marks[0], 100.0), around(marks[1], 100.0)), ((0.0, 35.0), (30.0, 100.0)));
    }

    #[test]
    fn volumes() {
        let e = |sounds: &[u32]| Export { format: Format::Original, quality: 65, sounds: sounds.into(), blur: None, keys: None };
        assert_eq!((e(&[100, 0]).slow(), e(&[100, 150]).slow()), (false, true));
        assert_eq!((next_volume(100), next_volume(200), next_volume(0)), (125, 25, 25));
        assert_eq!((soft_limit(-0.5), soft_limit(0.9)), (-0.5, 0.9));
        assert!(soft_limit(2.0) <= 1.0 && soft_limit(-1.0) < -0.95 && soft_limit(1.0) > soft_limit(0.95));
    }

    #[test]
    fn converted_clips_get_smaller_with_quality() {
        let rate = |q| target_bitrate(20e6, Codec::H264, Codec::Hevc, q);
        assert_eq!(rate(100), 20_000_000);
        assert_eq!(rate(0), (20e6 * 0.7 * 0.12) as u32);
        assert!(rate(25) < rate(65) && rate(65) < rate(85) && rate(85) < 14_000_000);
        assert_eq!(target_bitrate(20e6, Codec::H264, Codec::H264, 100), 20_000_000);
    }

    #[test]
    fn trim_handles_stay_inside_and_apart() {
        assert_eq!(move_trim((0.0, 10.0), true, 3.0, 10.0), (3.0, 10.0));
        assert_eq!(move_trim((3.0, 10.0), false, 1.0, 10.0), (3.0, 3.2));
        assert_eq!(move_trim((3.0, 5.0), true, 9.0, 10.0), (4.8, 5.0));
        assert_eq!(move_trim((3.0, 5.0), true, -1.0, 10.0), (0.0, 5.0));
        assert_eq!(move_trim((3.0, 5.0), false, 99.0, 10.0), (3.0, 10.0));
        assert_eq!(move_trim((0.0, 1.0), false, 0.0, 1.0), (0.0, 0.1));
    }

    #[test]
    fn the_bar_and_the_clip_agree() {
        assert_eq!(time_at(50.0, 200.0, 60.0), 15.0);
        assert_eq!((time_at(-5.0, 200.0, 60.0), time_at(900.0, 200.0, 60.0), time_at(5.0, 0.0, 60.0)), (0.0, 60.0, 0.0));
        assert_eq!((x_at(15.0, 200.0, 60.0), x_at(99.0, 200.0, 60.0), x_at(1.0, 200.0, 0.0)), (50.0, 200.0, 0.0));
    }

    #[test]
    fn steps_go_one_frame_and_stop_at_the_ends() {
        // What a 75 Hz screen leaves of 60 fps: three frames of 13.3 ms, then one of 26.7 ms.
        let times: Vec<f64> = (0..125).filter(|n| n % 5 != 4).map(|n| n as f64 / 75.0).collect();
        let length = 125.0 / 75.0;
        let mut at = 0.0;
        for n in 1..times.len() {
            at = step(at, true, &times, length).unwrap();
            assert_eq!(frame_at(at, &times), n);
        }
        assert!(at < length && step(at, true, &times, length).is_none());
        for n in (0..times.len() - 1).rev() {
            at = step(at, false, &times, length).unwrap();
            assert_eq!(frame_at(at, &times), n);
        }
        assert!(step(at, false, &times, length).is_none());
        // From a frame's own time, as the player gives it.
        assert_eq!(frame_at(step(times[3], true, &times, length).unwrap(), &times), 4);
        // The player's times can be a rounding step before the file's.
        assert_eq!(frame_at(times[7] - 1e-5, &times), 7);
        assert!(step(0.0, true, &[], 0.0).is_none() && step(0.0, false, &[], 0.0).is_none());
    }

    #[test]
    fn long_choices_become_a_list() {
        let fits = Choice::ALL.map(|c| fits_as_segments(c.labels(), 330.0));
        assert_eq!(fits, [false, true, true, true, true, false, true, false, false, false, false]);
    }

    #[test]
    fn every_choice_can_be_picked() {
        let mut s = Settings::default();
        for c in Choice::ALL {
            assert!(c.picked(&s).is_some(), "{c:?} doesn't offer the default");
            for i in 0..c.labels().len() {
                c.pick(&mut s, i);
                assert_eq!(c.picked(&s), Some(i));
            }
        }
        s.fps = 75;
        assert_eq!(Choice::Rate.picked(&s), None);
    }

    #[test]
    fn keys_move_in_a_list_without_leaving_it() {
        assert_eq!((move_in_list(0, "up", 3), move_in_list(0, "down", 3), move_in_list(2, "down", 3)), (Some(0), Some(1), Some(2)));
        assert_eq!((move_in_list(1, "home", 3), move_in_list(1, "end", 3), move_in_list(1, "a", 3)), (Some(0), Some(2), None));
    }

    #[test]
    fn pictures_fit() {
        assert_eq!(picture_height(800.0, None, 1000.0), 450.0);
        assert_eq!(picture_height(800.0, Some((1000, 1000)), 1000.0), 600.0);
        assert_eq!(picture_height(800.0, Some((1920, 1080)), 300.0), 300.0);
    }

    #[test]
    fn texts() {
        assert_eq!((ago(59), ago(3599), ago(7200), ago(200_000)), ("Just now".into(), "59m ago".into(), "2h ago".into(), "2d ago".into()));
        assert_eq!((size(12_400), size(12_340_000), size(2_345_000_000)), ("12 KB".into(), "12.3 MB".into(), "2.35 GB".into()));
        assert_eq!(spread((1..=100).map(f64::from).collect()), Some((50.5, 99.0, 100.0)));
        assert_eq!(spread(vec![]), None);
    }
}
