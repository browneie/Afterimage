use crate::{
    mp4::Clip,
    tool,
};
use Kind::*;
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    process::Command,
    sync::atomic::AtomicBool,
};

#[derive(Clone, Copy)]
pub enum Kind {
    Toggle,
    /// Lowest, highest, and how far a press goes.
    Slider(f64, f64, f64),
    Pick(&'static [&'static str]),
    /// Frames a second, or times the clip's own: "1200" or "5x".
    Rate,
    /// Typed in, when it passes the check.
    Text(fn(&str) -> bool),
}

/// One of f0e blur's settings, by the name it has in blur's config files.
pub struct Setting {
    pub key: &'static str,
    pub title: &'static str,
    pub kind: Kind,
    initial: &'static str,
    pub hint: &'static str,
    shown: fn(&Preset) -> bool,
}

const fn setting(key: &'static str, title: &'static str, kind: Kind, initial: &'static str, hint: &'static str, shown: fn(&Preset) -> bool) -> Setting {
    Setting { key, title, kind, initial, hint, shown }
}

const WEIGHTINGS: &[&str] = &["equal", "gaussian_sym", "vegas", "pyramid", "gaussian", "ascending", "descending", "gaussian_reverse"];

/// Blur's settings in the groups they're shown in. The last group only counts while "advanced" is on.
pub const GROUPS: [(&str, &[Setting]); 8] = [
    ("Blur", &[
        setting("blur", "Blur", Toggle, "true", "", |_| true),
        setting("blur amount", "Amount", Slider(0., 2., 0.1), "1", "", |p| p.on("blur")),
        setting("blur output fps", "Output fps", Slider(0., 120., 10.), "60", "0 is the same as the clip", |p| p.on("blur")),
        setting("blur weighting", "Weighting", Pick(WEIGHTINGS), "equal", "", |p| p.on("blur")),
        setting("blur gamma", "Gamma", Slider(1., 10., 0.1), "1", "", |p| p.on("blur")),
    ]),
    ("Interpolation", &[
        setting("interpolate", "Interpolation", Toggle, "true", "Makes up frames in between, so the blur is smooth", |_| true),
        setting("interpolated fps", "Interpolated fps", Rate, "1200", "More takes longer. 5x is five times the clip's own", |p| p.on("interpolate")),
        setting("interpolation method", "Method", Pick(&["svp", "rife"]), "svp", "rife is slower", |p| p.on("interpolate")),
        setting("pre-interpolate", "Pre-interpolation", Toggle, "false", "Some frames with rife first, the rest with svp", Preset::uses_svp),
        setting("pre-interpolated fps", "Pre-interpolated fps", Rate, "360", "", |p| p.uses_svp() && p.on("pre-interpolate")),
    ]),
    ("Deduplication", &[
        setting("deduplicate", "Deduplicate", Toggle, "true", "Fills in frames the game repeated", |_| true),
        setting("deduplicate method", "Method", Pick(&["svp", "rife", "old"]), "svp", "", |p| p.on("deduplicate")),
    ]),
    ("Graphics card", &[
        setting("gpu decoding", "GPU decoding", Toggle, "true", "", |_| true),
        setting("gpu interpolation", "GPU interpolation", Toggle, "true", "", |_| true),
    ]),
    ("Timescale", &[
        setting("timescale", "Timescale", Toggle, "false", "Speeds the clip up or slows it down", |_| true),
        setting("input timescale", "Input timescale", Slider(0.25, 2., 0.05), "1", "", |p| p.on("timescale")),
        setting("output timescale", "Output timescale", Slider(0.25, 2., 0.05), "1", "", |p| p.on("timescale")),
        setting("adjust timescaled audio pitch", "Change the pitch too", Toggle, "false", "", |p| p.on("timescale")),
    ]),
    ("Filters", &[
        setting("filters", "Filters", Toggle, "false", "", |_| true),
        setting("brightness", "Brightness", Slider(0., 2., 0.05), "1", "", |p| p.on("filters")),
        setting("saturation", "Saturation", Slider(0., 2., 0.05), "1", "", |p| p.on("filters")),
        setting("contrast", "Contrast", Slider(0., 2., 0.05), "1", "", |p| p.on("filters")),
    ]),
    ("Advanced", &[setting("advanced", "Advanced", Toggle, "false", "", |_| true)]),
    ("", &[
        setting("deduplicate range", "Deduplicate range", Slider(-1., 10., 1.), "2", "-1 is no limit", Preset::advanced),
        setting("deduplicate threshold", "Deduplicate threshold", Text(|t| t.parse::<f64>().is_ok() && t.bytes().all(|b| b.is_ascii_digit() || b == b'.')), "0.001", "", Preset::advanced),
        setting("svp interpolation preset", "SVP preset", Pick(&["weak", "film", "smooth", "animation", "default", "test"]), "weak", "", Preset::advanced),
        setting("svp interpolation algorithm", "SVP algorithm", Pick(&["1", "2", "11", "13", "21", "23"]), "13", "", Preset::advanced),
        setting("interpolation block size", "Block size", Pick(&["4", "8", "16", "32"]), "8", "", Preset::advanced),
        setting("interpolation mask area", "Mask area", Slider(0., 500., 10.), "0", "", Preset::advanced),
        setting("rife model", "RIFE model", Text(model), "rife-v4.26_ensembleFalse", "", Preset::advanced),
        setting("blur weighting gaussian std dev", "Gaussian std dev", Slider(0.01, 10., 0.1), "1", "", Preset::advanced),
        setting("blur weighting gaussian mean", "Gaussian mean", Slider(0., 2., 0.1), "2", "", Preset::advanced),
        setting("blur weighting gaussian bound", "Gaussian bound", Text(bound), "[0,2]", "", Preset::advanced),
        setting("manual svp", "Manual SVP", Toggle, "false", "", Preset::advanced),
        setting("super string", "Super string", Text(braces), "", "", |p| p.advanced() && p.on("manual svp")),
        setting("vectors string", "Vectors string", Text(braces), "", "", |p| p.advanced() && p.on("manual svp")),
        setting("smooth string", "Smooth string", Text(braces), "", "", |p| p.advanced() && p.on("manual svp")),
    ]),
];

fn model(t: &str) -> bool {
    t.starts_with(|c: char| c.is_ascii_alphanumeric()) && t.bytes().all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
}

/// "[0,2]"
fn bound(t: &str) -> bool {
    let number = |n: &str| n.trim().parse::<f64>().is_ok_and(f64::is_finite) && n.trim().bytes().all(|b| b.is_ascii_digit() || b"-.".contains(&b));
    t.strip_prefix('[').and_then(|t| t.strip_suffix(']')).and_then(|t| t.split_once(',')).is_some_and(|(a, b)| number(a) && number(b))
}

fn braces(t: &str) -> bool {
    t.is_empty() || (t.starts_with('{') && t.ends_with('}') && !t.contains(['\n', '\r']))
}

fn all() -> impl Iterator<Item = &'static Setting> {
    GROUPS.iter().flat_map(|g| g.1)
}

fn find(key: &str) -> Option<&'static Setting> {
    all().find(|s| s.key == key)
}

/// At most two decimals.
fn number(v: f64) -> String {
    ((v * 100.).round() / 100.).to_string()
}

impl Setting {
    /// The value as blur should get it, or None when it can't be one. Configs come from other people, so nothing else gets through.
    fn clean(&self, text: &str) -> Option<String> {
        let t = text.trim();
        let whole = |t: &str, most: usize| (1..=most).contains(&t.len()) && t.bytes().all(|b| b.is_ascii_digit());
        let fine = match self.kind {
            _ if t.len() > 2000 => false,
            Toggle => matches!(t, "true" | "false"),
            // Weights of one's own, like "1, 2, 1".
            Pick(options) => options.contains(&t) || (self.key == "blur weighting" && t.contains(',') && t.split(',').all(|w| whole(w.trim(), 4))),
            Rate => match t.strip_suffix('x') {
                Some(times) => times.parse::<f64>().is_ok_and(|v| (1. ..100.).contains(&v)) && times.bytes().all(|b| b.is_ascii_digit() || b == b'.'),
                None => whole(t, 5) && !t.starts_with('0'),
            },
            Text(check) => check(t),
            // Blur's own sliders stop there too, but a config may go further.
            Slider(low, high, _) => {
                let more = if self.key.ends_with("timescale") { 1. } else { 5. };
                return t.parse::<f64>().ok().filter(|v| v.is_finite()).map(|v| number(v.clamp(low, high * more)));
            }
        };
        fine.then(|| t.into())
    }
}

/// A named set of f0e blur's settings. `values` has only the ones that differ from blur's own.
#[derive(Clone, PartialEq, Debug, Serialize, Deserialize)]
pub struct Preset {
    pub name: String,
    values: BTreeMap<String, String>,
}

impl Preset {
    fn new(name: &str, values: &[(&str, &str)]) -> Self {
        Self { name: name.into(), values: values.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect() }
    }

    pub fn usual() -> Vec<Self> {
        vec![
            Self::new("Default", &[("blur amount", "1.6"), ("blur output fps", "0"), ("blur weighting", "gaussian_sym")]),
            Self::new("Light", &[("blur amount", "0.7"), ("blur output fps", "0"), ("blur weighting", "gaussian_sym")]),
            Self::new("Heavy", &[("blur amount", "2"), ("blur output fps", "60"), ("interpolated fps", "2400")]),
        ]
    }

    /// A copy with another name.
    pub fn named(self, name: &str) -> Self {
        Self { name: name.into(), ..self }
    }

    pub fn get(&self, key: &str) -> &str {
        self.values.get(key).map(String::as_str).unwrap_or_else(|| find(key).map_or("", |s| s.initial))
    }

    /// False when this setting can't have that value.
    pub fn set(&mut self, key: &str, value: &str) -> bool {
        let clean = find(key).and_then(|s| s.clean(value));
        clean.map(|v| self.values.insert(key.into(), v)).is_some()
    }

    /// The next value one way or the other.
    pub fn step(&mut self, s: &Setting, up: bool) {
        let now = self.get(s.key).to_string();
        let way = if up { 1. } else { -1. };
        let next = match s.kind {
            Toggle => (now != "true").to_string(),
            Slider(low, high, by) => number((now.parse::<f64>().unwrap_or(low) + by * way).clamp(low, high)),
            Pick(options) => {
                let at = options.iter().position(|o| *o == now).unwrap_or(0) as i64 + way as i64;
                options[at.rem_euclid(options.len() as i64) as usize].into()
            }
            Rate => match now.strip_suffix('x') {
                Some(times) => format!("{}x", number((times.parse::<f64>().unwrap_or(5.) + way).clamp(1., 99.))),
                None => ((now.parse::<i64>().unwrap_or(1200) + 60 * way as i64).clamp(60, 9960)).to_string(),
            },
            Text(_) => return,
        };
        self.set(s.key, &next);
    }

    fn on(&self, key: &str) -> bool {
        self.get(key) == "true"
    }

    fn uses_svp(&self) -> bool {
        self.on("interpolate") && self.get("interpolation method") != "rife"
    }

    fn advanced(&self) -> bool {
        self.on("advanced")
    }

    pub fn shows(&self, s: &Setting) -> bool {
        (s.shown)(self)
    }

    fn scale(&self, key: &str) -> f64 {
        if self.on("timescale") { self.get(key).parse().unwrap_or(1.) } else { 1. }
    }

    /// How much faster the saved clip plays.
    pub fn speed(&self) -> f64 {
        self.scale("output timescale") / self.scale("input timescale")
    }

    /// A blur config file's settings. None when it isn't one.
    pub fn read(config: &str, name: &str) -> Option<Self> {
        let mut preset = Self::new(name, &[]);
        let mut known = 0;
        for (key, value) in config.lines().filter_map(|l| l.split_once(':')) {
            if find(key.trim()).is_some() {
                known += 1;
                preset.set(key.trim(), value);
            }
        }
        (known > 2).then_some(preset)
    }

    /// What's written for blur to follow. The speed is changed in `render`, so that the sound keeps up.
    fn config(&self, clip_fps: u32) -> String {
        let output = self.scale("output timescale");
        let mut text = String::from("[blur v2.45]\n");
        for s in all().filter(|s| s.key != "advanced" && !s.key.contains("timescale")) {
            let advanced = GROUPS[GROUPS.len() - 1].1.iter().any(|a| a.key == s.key);
            let mut value = if advanced && !self.advanced() { s.initial } else { self.get(s.key) }.to_string();
            if s.key == "blur output fps" && value == "0" {
                value = clip_fps.to_string();
            }
            if let (Rate, Ok(fps)) = (s.kind, value.parse::<f64>()) {
                value = (fps * output).round().max(1.).to_string();
            }
            text += &format!("{}: {value}\n", s.key);
        }
        // Without B-frames, which this program's own reader doesn't know.
        text + "timescale: false\npreview: false\nadvanced: true\nvideo container: mp4\ncustom ffmpeg filters: -c:v libx264 -preset veryfast -crf 10 -bf 0\ndebug: false\n"
    }

    /// The sound at this preset's speed, the way blur does it: the input changes the pitch, the output only when asked.
    fn sound_filter(&self) -> String {
        let pitched = |by: f64| format!(",asetrate={},aresample=48000", (48000. * by).round());
        let (input, output) = (self.scale("input timescale"), self.scale("output timescale"));
        let mut text = String::from("aresample=48000");
        if input != 1. {
            text += &pitched(1. / input);
        }
        if output != 1. && self.on("adjust timescaled audio pitch") {
            text += &pitched(output);
        } else if output != 1. {
            // One atempo only goes down to half speed.
            let parts = if output < 0.5 { vec![output.sqrt(); 2] } else { vec![output] };
            parts.iter().for_each(|p| text += &format!(",atempo={p:.6}"));
        }
        text
    }
}

/// The rate frames come at while the picture moves: the usual gap between two.
fn steady_fps(times: &[f64]) -> u32 {
    let mut gaps: Vec<_> = times.windows(2).map(|t| t[1] - t[0]).filter(|g| *g > 0.001).collect();
    gaps.sort_by(f64::total_cmp);
    gaps.get(gaps.len() / 2).map_or(60, |g| (1. / g).round().clamp(10., 240.) as u32)
}

/// The last "28.3% complete" in what blur says, as 0 to 1.
fn fraction(text: &str) -> Option<f64> {
    let before = &text[..text.rfind("% complete")?];
    let start = before.rfind(|c: char| !c.is_ascii_digit() && c != '.').map_or(0, |i| i + before[i..].chars().next().unwrap().len_utf8());
    before[start..].parse::<f64>().ok().map(|v| v / 100.)
}

/// f0e's blur (github.com/f0e/blur) is a program of its own: it's GPL-3.0 and nothing of it is in here.
pub struct Tools {
    pub blur: PathBuf,
    pub ffmpeg: PathBuf,
}

/// The blurred part of a clip in a folder of its own, which goes away with this.
pub struct Blurred {
    folder: PathBuf,
    pub clip: PathBuf,
}

impl Drop for Blurred {
    fn drop(&mut self) {
        // After stopping blur, its helpers can hold on to their files for a moment.
        for _ in 0..10 {
            if std::fs::remove_dir_all(&self.folder).is_ok() || !self.folder.exists() {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(200));
        }
    }
}

#[allow(clippy::too_many_arguments)]
/// Blurs a part of a clip, with the sound tracks that aren't at 0 in `sounds`. They all have to be at 0 or 100.
pub fn render(tools: &Tools, source: &Path, from: f64, to: f64, sounds: &[u32], preset: &Preset, progress: impl Fn(f64) + Sync, stop: &AtomicBool) -> Result<Blurred> {
    let mut clip = Clip::open(source)?;
    let fps = steady_fps(&clip.times());
    let speed = preset.speed();
    static COUNT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    let folder = std::env::temp_dir().join(format!("Afterimage-blur-{}-{}", std::process::id(), COUNT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)));
    std::fs::create_dir_all(&folder)?;
    let work = Blurred { clip: folder.join("clip.mp4"), folder };
    let file = |name: &str| work.folder.join(name);
    let (part, picture, config) = (file("part.mp4"), file("picture.mp4"), file("blur.cfg"));
    let ffmpeg = || {
        let mut c = Command::new(&tools.ffmpeg);
        c.args(["-nostdin", "-loglevel", "error", "-y"]);
        c
    };
    let cut = |c: &mut Command| {
        c.args(["-ss", &format!("{from:.4}"), "-t", &format!("{:.4}", to - from), "-i"]).arg(source);
    };
    // Clips only have frames when something moved. Blur counts on a steady rate, or it would play too fast.
    let rate = format!("{:.4}", fps as f64 * speed);
    let mut c = ffmpeg();
    cut(&mut c);
    let pace = if speed == 1. { String::new() } else { format!(",setpts=N/({rate}*TB)") };
    c.args(["-map", "0:v:0", "-vf", &format!("fps={fps}:start_time=0{pace}")]);
    if speed != 1. {
        c.args(["-r", &rate]);
    }
    // The last frame may have stayed on screen past the end.
    c.args(["-t", &format!("{:.4}", (to - from) / speed), "-c:v", "libx264", "-preset", "ultrafast", "-crf", "8"]).arg(&part);
    tool::run(&mut c, stop, |_| (), || ())?;
    std::fs::write(&config, preset.config(fps))?;
    let mut c = Command::new(&tools.blur);
    c.arg("-i").arg(&part).arg("-o").arg(&picture).arg("-c").arg(&config);
    let heard = |text: &str| {
        if let Some(done) = fraction(text) {
            progress(done);
        }
    };
    let said = tool::run(&mut c, stop, heard, || ()).context("blur couldn't do this clip")?;
    // Blur doesn't always say so when it fails.
    let last = || {
            let why = |l: &&str| ["error", "fail", "couldn't", "can't"].iter().any(|w| l.to_lowercase().contains(w));
            said.lines().map(str::trim).find(|l| l.contains("exception:")).or_else(|| said.lines().map(str::trim).find(why)).unwrap_or("try a shorter part")
        }.chars().take(300).collect::<String>();
    ensure!(picture.exists(), "blur couldn't do this clip: {}", last());
    if speed == 1. {
        clip.save(Some(&mut Clip::open(&picture)?), from, to, sounds, &work.clip)?;
        return Ok(work);
    }
    let mut c = ffmpeg();
    c.arg("-i").arg(&picture);
    cut(&mut c);
    c.args(["-map", "0:v:0"]);
    let names = clip.sounds();
    for (n, i) in (0..names.len()).filter(|i| sounds.get(*i) != Some(&0)).enumerate() {
        c.args(["-map", &format!("1:a:{i}"), &format!("-metadata:s:a:{n}"), &format!("handler_name={}", names[i].0)]);
    }
    c.args(["-c:v", "copy", "-af", &preset.sound_filter(), "-c:a", "aac", "-b:a", "256k", "-ac", "2"]).arg(&work.clip);
    tool::run(&mut c, stop, |_| (), || ())?;
    Ok(work)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{media::Codec, mp4::tests::sample};

    #[test]
    fn values_that_blur_cant_take_are_refused() {
        let mut p = Preset::new("x", &[]);
        for (key, good) in [("blur", "false"), ("blur amount", "1.25"), ("blur weighting", "1, 2,1"), ("interpolated fps", "5x"), ("interpolated fps", "2400"), ("rife model", "rife-v4.6"),
            ("blur weighting gaussian bound", "[-1, 2.5]"), ("super string", "{a:1}"), ("deduplicate threshold", "0.01")]
        {
            assert!(p.set(key, good) && p.get(key) == good, "{key} {good}");
        }
        for (key, bad) in [("blur", "yes"), ("blur amount", "NaN"), ("blur amount", "a"), ("blur weighting", "best"), ("blur weighting", "1"), ("interpolated fps", "0"), ("interpolated fps", "100x"),
            ("interpolated fps", "x"), ("rife model", "../x"), ("rife model", ""), ("blur weighting gaussian bound", "[1]"), ("super string", "a"), ("super string", "{\n}"), ("nothing", "1"),
            ("deduplicate threshold", "-1")]
        {
            assert!(!p.set(key, bad), "{key} {bad}");
        }
        assert!(p.set("blur amount", "99") && p.get("blur amount") == "10");
        assert!(p.set("output timescale", "9") && p.get("output timescale") == "2");
        for s in all() {
            assert!(s.clean(s.initial).as_deref() == Some(s.initial), "{}", s.key);
        }
    }

    #[test]
    fn configs_are_read_and_written() {
        let p = &Preset::usual()[0];
        let text = p.config(120);
        for line in ["[blur v2.45]", "blur amount: 1.6", "blur output fps: 120", "blur weighting: gaussian_sym", "interpolated fps: 1200", "deduplicate range: 2", "timescale: false", "advanced: true"] {
            assert!(text.lines().any(|l| l == line), "{line} is missing in {text}");
        }
        let again = Preset::read(&text, "again").unwrap();
        assert_eq!((again.get("blur amount"), again.get("blur output fps")), ("1.6", "120"));
        assert!(Preset::read("a: b\nc: d", "no").is_none());
        let mut fast = p.clone();
        fast.values.extend([("timescale".into(), "true".into()), ("output timescale".into(), "0.4".into())]);
        assert!(fast.config(60).contains("interpolated fps: 480\n") && (fast.speed() - 0.4).abs() < 1e-9);
        assert_eq!(fast.sound_filter(), "aresample=48000,atempo=0.632456,atempo=0.632456");
    }

    #[test]
    fn steps_stay_in_range() {
        let mut p = Preset::new("x", &[]);
        for s in all() {
            (0..300).for_each(|i| p.step(s, i < 200));
            assert!(s.clean(p.get(s.key)).as_deref() == Some(p.get(s.key)), "{} became {}", s.key, p.get(s.key));
        }
    }

    #[test]
    fn progress_and_rates() {
        assert_eq!(fraction("a 1.5% complete\r25% complete, eta"), Some(0.25));
        assert_eq!((fraction("5%"), fraction("% complete"), fraction("é7% complete")), (None, None, Some(0.07)));
        assert_eq!((steady_fps(&[]), steady_fps(&[0., 1. / 60., 2. / 60., 3.]), steady_fps(&[0., 0.0001, 0.0002])), (60, 60, 60));
    }

    /// With f0e blur on this computer: BLUR=<blur-cli> FFMPEG=<ffmpeg> cargo test really_blurs -- --ignored
    #[test]
    #[ignore]
    fn really_blurs() {
        let tools = Tools { blur: std::env::var("BLUR").unwrap().into(), ffmpeg: std::env::var("FFMPEG").unwrap().into() };
        let folder = std::env::temp_dir().join(format!("afterimage-test-blur-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        let clip = folder.join("clip.mp4");
        sample(&clip, Codec::H264);
        let go = AtomicBool::new(false);
        for (speed, length) in [("1", 2.), ("0.5", 4.)] {
            let mut p = Preset::usual()[0].clone();
            p.set("timescale", "true");
            p.set("output timescale", speed);
            let most = std::sync::Mutex::new(0.0f64);
            let made = render(&tools, &clip, 1., 3., &[100], &p, |d| *most.lock().unwrap() = d, &go).unwrap();
            let c = Clip::open(&made.clip).unwrap();
            println!("{speed}: {:.2} s, {} frames, {:?}, up to {}", c.seconds(), c.frames(), c.sounds(), most.lock().unwrap());
            assert!((c.seconds() - length).abs() < 0.1 && (c.sounds()[0].1 - length).abs() < 0.1 && c.sounds()[0].0 == "System");
            let at = made.folder.clone();
            drop(made);
            assert!(!at.exists());
        }
        std::fs::remove_dir_all(folder).unwrap();
    }
}
