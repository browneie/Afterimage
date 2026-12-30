use anyhow::{Context, Result};
use std::{
    f64::consts::TAU,
    fs::File,
    io::Write,
    path::Path,
    sync::{Arc, Mutex},
    time::Instant,
};

/// The test's results, one line at a time. Every line is on the drive before the next step, so a crash keeps them all.
#[derive(Clone)]
pub struct Report(Arc<Inner>);

struct Inner {
    file: Mutex<File>,
    started: Instant,
    /// What to leave out of the report, and what to write instead.
    private: Vec<(String, &'static str)>,
    passed: Mutex<[u32; 3]>,
}

impl Report {
    /// Panics are written to it too, from now on.
    pub fn create(path: &Path) -> Result<Self> {
        let file = File::create(path).context("The report can't be written")?;
        let private = [("USERPROFILE", "(user folder)"), ("USERNAME", "(user)"), ("COMPUTERNAME", "(this PC)")];
        let private = private.into_iter().filter_map(|(k, to)| Some((std::env::var(k).ok().filter(|v| !v.is_empty())?, to))).collect();
        let report = Self(Arc::new(Inner { file: Mutex::new(file), started: Instant::now(), private, passed: Mutex::default() }));
        let (panicked, before) = (report.clone(), std::panic::take_hook());
        std::panic::set_hook(Box::new(move |info| {
            panicked.fail("Panic", &format!("{info}\n{}", std::backtrace::Backtrace::force_capture()));
            before(info);
        }));
        Ok(report)
    }

    fn line(&self, kind: &str, name: &str, detail: &str) {
        let text = scrub(&format!("{kind:<8}{name}{}{detail}", if detail.is_empty() { "" } else { ": " }), &self.0.private);
        let text = format!("[{:6.1} s] {}\r\n", self.0.started.elapsed().as_secs_f64(), text.trim_end().replace('\n', "\r\n             "));
        let mut file = self.0.file.lock().unwrap_or_else(|e| e.into_inner());
        // There's nowhere left to say that the report itself can't be written.
        let _ = file.write_all(text.as_bytes()).and_then(|_| file.sync_data());
    }

    fn count(&self, kind: usize) {
        self.0.passed.lock().unwrap_or_else(|e| e.into_inner())[kind] += 1;
    }

    pub fn pass(&self, name: &str, detail: &str) {
        self.count(0);
        self.line("PASS", name, detail);
    }

    pub fn fail(&self, name: &str, detail: &str) {
        self.count(1);
        self.line("FAIL", name, detail);
    }

    pub fn skip(&self, name: &str, why: &str) {
        self.count(2);
        self.line("SKIPPED", name, why);
    }

    /// A measurement.
    pub fn note(&self, name: &str, value: &str) {
        self.line("", name, value);
    }

    /// What it's busy with now, so a report that stops there shows where.
    pub fn doing(&self, name: &str) {
        self.line("...", name, "");
    }

    pub fn finish(&self) {
        let [passed, failed, skipped] = *self.0.passed.lock().unwrap_or_else(|e| e.into_inner());
        self.line("DONE", &format!("{passed} passed, {failed} failed, {skipped} skipped"), "");
    }
}

/// Replaces whole words and paths, in any case. "Al" isn't taken out of "Also".
fn scrub(text: &str, private: &[(String, &str)]) -> String {
    let mut text: Vec<char> = text.chars().collect();
    let same = |a: char, b: char| a == b || a.to_lowercase().eq(b.to_lowercase());
    for (secret, instead) in private {
        let secret: Vec<char> = secret.chars().collect();
        let (mut out, mut i) = (Vec::new(), 0);
        while i < text.len() {
            let end = i + secret.len();
            let edge = |at: Option<&char>| at.is_none_or(|c| !c.is_alphanumeric());
            if end <= text.len()
                && text[i..end].iter().zip(&secret).all(|(a, b)| same(*a, *b))
                && edge(i.checked_sub(1).and_then(|b| text.get(b)))
                && edge(text.get(end))
            {
                out.extend(instead.chars());
                i = end;
            } else {
                out.push(text[i]);
                i += 1;
            }
        }
        text = out;
    }
    text.into_iter().collect()
}

/// "average 16.7, 99% under 17.1, worst 1% 18.0, worst 0.1% 25.0, worst 33.4 ms". The worst 1% is the average of those.
pub fn spread(ms: &[f64]) -> String {
    if ms.is_empty() {
        return "nothing measured".into();
    }
    let mut v = ms.to_vec();
    v.sort_by(f64::total_cmp);
    let average = |v: &[f64]| v.iter().sum::<f64>() / v.len() as f64;
    let worst = |part: usize| average(&v[v.len() - v.len().div_ceil(part)..]);
    let under = v[(v.len() * 99).div_ceil(100) - 1];
    format!(
        "average {:.2}, 99% under {under:.2}, worst 1% {:.2}, worst 0.1% {:.2}, worst {:.2} ms",
        average(&v),
        worst(100),
        worst(1000),
        v[v.len() - 1]
    )
}

/// How much a value rises per minute, from (seconds, value) pairs: the slope of the line that fits them best.
pub fn per_minute(points: &[(f64, f64)]) -> f64 {
    let n = points.len().max(1) as f64;
    let (x, y) = points.iter().fold((0.0, 0.0), |s, p| (s.0 + p.0 / n, s.1 + p.1 / n));
    let (top, bottom) = points.iter().fold((0.0, 0.0), |s, p| (s.0 + (p.0 - x) * (p.1 - y), s.1 + (p.0 - x) * (p.0 - x)));
    if bottom > 0.0 { top / bottom * 60.0 } else { 0.0 }
}

/// How strong a tone is in a piece of stereo sound at 48 kHz, 0 to 1.
fn tone(samples: &[f32], hz: f64) -> f64 {
    let n = samples.len() / 2;
    let (mut a, mut b) = (0.0, 0.0);
    for (i, s) in samples.as_chunks::<2>().0.iter().enumerate() {
        let (sin, cos) = (i as f64 * hz * TAU / 48_000.0).sin_cos();
        a += (s[0] + s[1]) as f64 / 2.0 * cos;
        b += (s[0] + s[1]) as f64 / 2.0 * sin;
    }
    a.hypot(b) * 2.0 / n.max(1) as f64
}

/// Where in stereo sound at 48 kHz a tone begins, in seconds, and how loud it gets in dB. None when it isn't there.
pub fn find_tone(samples: &[f32], hz: f64) -> Option<(f64, f64)> {
    // 10 ms at a time, every 2 ms.
    let (window, step) = (480 * 2, 96 * 2);
    let levels: Vec<f64> = (0..samples.len().saturating_sub(window) / step).map(|i| tone(&samples[i * step..i * step + window], hz)).collect();
    let peak = levels.iter().copied().fold(0.0, f64::max);
    // Around -60 dB. Real notes are far louder.
    if peak < 0.001 {
        return None;
    }
    // The tone covers half the window when half its strength is reached.
    let first = levels.iter().position(|l| *l >= peak / 2.0)?;
    Some(((first * step + window / 2) as f64 / 96_000.0, 20.0 * peak.log10()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn private_words_are_left_out() {
        let private = [("C:\\Users\\Al".to_string(), "(user folder)"), ("Al".to_string(), "(user)")];
        assert_eq!(scrub("c:\\users\\al\\Videos, AL's PC. Also", &private), "(user folder)\\Videos, (user)'s PC. Also");
        assert_eq!(scrub("", &private), "");
    }

    #[test]
    fn a_report_is_whole_after_every_line() {
        let path = std::env::temp_dir().join(format!("report-{}.txt", std::process::id()));
        let r = Report::create(&path).unwrap();
        r.pass("One", "fine");
        r.fail("Two", "first\nsecond");
        assert_eq!(std::fs::read_to_string(&path).unwrap().lines().count(), 3);
        r.finish();
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains("PASS    One: fine\r\n") && text.contains("DONE    1 passed, 1 failed, 0 skipped"), "{text}");
        std::fs::remove_file(&path).unwrap();
    }

    #[test]
    fn numbers() {
        let ms: Vec<f64> = (1..=1000).map(f64::from).collect();
        assert_eq!(spread(&ms), "average 500.50, 99% under 990.00, worst 1% 995.50, worst 0.1% 1000.00, worst 1000.00 ms");
        assert_eq!(spread(&[2.0]), "average 2.00, 99% under 2.00, worst 1% 2.00, worst 0.1% 2.00, worst 2.00 ms");
        assert_eq!(spread(&[]), "nothing measured");
        assert!((per_minute(&[(0.0, 5.0), (30.0, 6.0), (60.0, 7.0)]) - 2.0).abs() < 1e-9);
        assert_eq!((per_minute(&[]), per_minute(&[(1.0, 1.0)])), (0.0, 0.0));
    }

    #[test]
    fn finds_a_tone_in_other_sound() {
        let sound = |hz: f64, from: usize| -> Vec<f32> {
            (0..48_000)
                .flat_map(|i| {
                    let t = |hz: f64| (i as f64 * hz * TAU / 48_000.0).sin();
                    let s = t(1000.0) * 0.02 + if i >= from { t(hz) * 0.05 } else { 0.0 };
                    [s as f32; 2]
                })
                .collect()
        };
        let (at, db) = find_tone(&sound(440.0, 24_000), 440.0).unwrap();
        assert!((at - 0.5).abs() < 0.004, "{at}");
        assert!((db + 26.0).abs() < 1.5, "{db}");
        assert_eq!(find_tone(&[0.0; 9600], 440.0), None);
        assert_eq!(find_tone(&[], 440.0), None);
    }
}
