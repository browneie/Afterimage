//! Which keys were held during a clip, and how they're drawn on it.

/// What's looked at, by the bit it has in a clip's note. The same as in the Mac app.
pub const Q: u32 = 1;
pub const W: u32 = 2;
pub const E: u32 = 4;
pub const R: u32 = 8;
pub const A: u32 = 16;
pub const S: u32 = 32;
pub const D: u32 = 64;
pub const F: u32 = 128;
pub const SHIFT: u32 = 256;
pub const CTRL: u32 = 512;
pub const SPACE: u32 = 1024;
pub const LEFT: u32 = 2048;
pub const RIGHT: u32 = 4096;

/// A key's bit, what's written on it, and where it sits and how wide it is, counted in keys.
pub const KEYS: [(u32, &str, f32, f32, f32); 13] = [
    (Q, "Q", 0.0, 0.0, 1.0),
    (W, "W", 1.0, 0.0, 1.0),
    (E, "E", 2.0, 0.0, 1.0),
    (R, "R", 3.0, 0.0, 1.0),
    (A, "A", 0.0, 1.0, 1.0),
    (S, "S", 1.0, 1.0, 1.0),
    (D, "D", 2.0, 1.0, 1.0),
    (F, "F", 3.0, 1.0, 1.0),
    (SHIFT, "Shift", 0.0, 2.0, 1.0),
    (CTRL, "Ctrl", 1.0, 2.0, 1.0),
    (SPACE, "Space", 2.0, 2.0, 2.0),
    (LEFT, "LMB", 4.25, 0.0, 1.0),
    (RIGHT, "RMB", 5.25, 0.0, 1.0),
];

/// Where on the clip they're drawn.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Place {
    BottomLeft,
    BottomMiddle,
    BottomRight,
    TopLeft,
    TopRight,
}

impl Place {
    pub const ALL: [Self; 5] = [Self::BottomLeft, Self::BottomMiddle, Self::BottomRight, Self::TopLeft, Self::TopRight];

    pub fn name(self) -> &'static str {
        match self {
            Self::BottomLeft => "Bottom left",
            Self::BottomMiddle => "Bottom middle",
            Self::BottomRight => "Bottom right",
            Self::TopLeft => "Top left",
            Self::TopRight => "Top right",
        }
    }
}

/// Each key's box in a picture of this size: left, top, width and height.
pub fn boxes(place: Place, width: u32, height: u32) -> [(u32, u32, u32, u32); KEYS.len()] {
    let unit = (width.min(height) / 20).max(8) as f32;
    let (step, margin) = (unit * 1.12, unit * 0.8);
    let (w, h) = (step * 6.25, step * 3.0);
    let x = match place {
        Place::BottomLeft | Place::TopLeft => margin,
        Place::BottomMiddle => (width as f32 - w) / 2.0,
        Place::BottomRight | Place::TopRight => width as f32 - w - margin,
    };
    let y = if matches!(place, Place::TopLeft | Place::TopRight) { margin } else { height as f32 - h - margin };
    KEYS.map(|(_, _, column, row, wide)| {
        let left = (x + column * step).max(0.0) as u32;
        let top = (y + row * step).max(0.0) as u32;
        (left, top, ((wide * step - unit * 0.12) as u32).min(width.saturating_sub(left)), (unit as u32).min(height.saturating_sub(top)))
    })
}

/// What was held, as changes: at `.0` milliseconds into the clip it became `.1`. Kept as "milliseconds since the last change.keys", in base 36.
#[derive(Clone, PartialEq, Debug, Default)]
pub struct Track(pub Vec<(i64, u32)>);

impl Track {
    pub fn parse(text: &str) -> Option<Self> {
        let mut at = 0i64;
        let one = |part: &str| {
            let (since, keys) = part.split_once('.')?;
            let since = i64::from_str_radix(since, 36).ok().filter(|s| *s >= 0)?;
            at = at.checked_add(since)?;
            Some((at, u32::from_str_radix(keys, 36).ok()?))
        };
        text.split(',').map(one).collect::<Option<Vec<_>>>().map(Self)
    }

    pub fn text(&self) -> String {
        let mut last = 0;
        let one = |(at, keys): &(i64, u32)| {
            let since = at - std::mem::replace(&mut last, *at);
            format!("{}.{}", base36(since as u64), base36(*keys as u64))
        };
        self.0.iter().map(one).collect::<Vec<_>>().join(",")
    }

    pub fn at(&self, time: i64) -> u32 {
        self.0[..self.0.partition_point(|c| c.0 <= time)].last().map_or(0, |c| c.1)
    }

    /// The part between two moments, timed from the first. None when nothing was pressed in it.
    pub fn part(&self, from: i64, to: i64) -> Option<Self> {
        let later = self.0.iter().filter(|c| c.0 > from && c.0 < to).map(|c| (c.0 - from, c.1));
        let part: Vec<_> = std::iter::once((0, self.at(from))).chain(later).collect();
        part.iter().any(|c| c.1 != 0).then_some(Self(part))
    }

    /// The same for a clip that plays `speed` times as fast.
    pub fn paced(&self, speed: f64) -> Self {
        Self(self.0.iter().map(|c| ((c.0 as f64 / speed) as i64, c.1)).collect())
    }
}

fn base36(mut n: u64) -> String {
    let mut digits = Vec::new();
    loop {
        digits.push(char::from_digit((n % 36) as u32, 36).unwrap());
        n /= 36;
        if n == 0 {
            return digits.iter().rev().collect();
        }
    }
}

#[cfg(windows)]
pub use watching::{Watcher, draw};

#[cfg(windows)]
mod watching {
    use super::*;
    use crate::{media::SECOND, system};
    use anyhow::{Result, ensure};
    use std::{
        sync::{
            Arc, Mutex,
            atomic::{AtomicBool, Ordering::Relaxed},
        },
        time::Duration,
    };
    use windows::{
        Win32::{
            Foundation::{COLORREF, RECT},
            Graphics::Gdi::*,
            UI::Input::KeyboardAndMouse::GetAsyncKeyState,
        },
        core::w,
    };

    const CODES: [(i32, u32); 13] = [
        (0x51, Q), (0x57, W), (0x45, E), (0x52, R), (0x41, A), (0x53, S), (0x44, D), (0x46, F), (0x10, SHIFT), (0x11, CTRL), (0x20, SPACE), (0x01, LEFT), (0x02, RIGHT),
    ];

    /// Notes which of these keys are held while a game is in front, by asking for their state now and then. It never sees any others.
    pub struct Watcher {
        /// On the clock that pictures are timed with.
        changes: Arc<Mutex<Vec<(i64, u32)>>>,
        on: Arc<AtomicBool>,
    }

    impl Watcher {
        pub fn start() -> Self {
            let (changes, on) = (Arc::new(Mutex::new(Vec::<(i64, u32)>::new())), Arc::new(AtomicBool::new(true)));
            let (list, go) = (changes.clone(), on.clone());
            std::thread::spawn(move || {
                let mut game = false;
                for turn in 0u32.. {
                    if !go.load(Relaxed) {
                        return;
                    }
                    if turn % 32 == 0 {
                        game = system::game_in_front();
                    }
                    let held = |c: &&(i32, u32)| unsafe { GetAsyncKeyState(c.0) } < 0;
                    let keys = if game { CODES.iter().filter(held).fold(0, |k, c| k | c.1) } else { 0 };
                    let mut list = list.lock().unwrap();
                    if list.last().map_or(0, |c| c.1) != keys {
                        list.push((system::now(), keys));
                        // Hours of play. What's older than any replay goes.
                        if list.len() > 400_000 {
                            list.drain(..200_000);
                        }
                    }
                    drop(list);
                    std::thread::sleep(Duration::from_millis(8));
                }
            });
            Self { changes, on }
        }

        /// What was held between two moments of the clock.
        pub fn track(&self, from: i64, to: i64) -> Option<Track> {
            let part = Track(self.changes.lock().unwrap().clone()).part(from, to)?;
            Some(Track(part.0.iter().map(|c| (c.0 / (SECOND / 1000), c.1)).collect()))
        }
    }

    impl Drop for Watcher {
        fn drop(&mut self) {
            self.on.store(false, Relaxed);
        }
    }

    /// A key as BGRA pixels.
    pub fn draw(label: &str, width: u32, height: u32, held: bool) -> Result<Vec<u8>> {
        let (w, h) = (width as i32, height as i32);
        let (back, front) = if held { (0xEBEBEB, 0x101010) } else { (0x202020, 0xF0F0F0) };
        unsafe {
            let dc = CreateCompatibleDC(None);
            let mut info = BITMAPINFO::default();
            info.bmiHeader = BITMAPINFOHEADER { biSize: size_of::<BITMAPINFOHEADER>() as u32, biWidth: w, biHeight: -h, biPlanes: 1, biBitCount: 32, ..Default::default() };
            let mut bits = std::ptr::null_mut();
            let picture = CreateDIBSection(Some(dc), &info, DIB_RGB_COLORS, &mut bits, None, 0);
            let mut pixels = Vec::new();
            if let Ok(picture) = &picture {
                let size = if label.len() > 1 { h * 30 / 100 } else { h * 55 / 100 };
                let font = CreateFontW(-size, 0, 0, 0, 700, 0, 0, 0, DEFAULT_CHARSET, OUT_DEFAULT_PRECIS, CLIP_DEFAULT_PRECIS, ANTIALIASED_QUALITY, 0, w!("Segoe UI"));
                let (old, old_font) = (SelectObject(dc, (*picture).into()), SelectObject(dc, font.into()));
                let (edge, fill) = (CreateSolidBrush(COLORREF(0x909090)), CreateSolidBrush(COLORREF(back)));
                let line = (h / 24).max(1);
                let mut all = RECT { left: 0, top: 0, right: w, bottom: h };
                FillRect(dc, &all, edge);
                FillRect(dc, &RECT { left: line, top: line, right: w - line, bottom: h - line }, fill);
                SetBkMode(dc, TRANSPARENT);
                SetTextColor(dc, COLORREF(front));
                let mut text: Vec<u16> = label.encode_utf16().collect();
                DrawTextW(dc, &mut text, &mut all, DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOCLIP);
                let _ = GdiFlush();
                pixels = std::slice::from_raw_parts(bits as *const u8, (width * height * 4) as usize).to_vec();
                pixels.as_chunks_mut::<4>().0.iter_mut().for_each(|p| p[3] = 255);
                SelectObject(dc, old);
                SelectObject(dc, old_font);
                for thing in [font.into(), edge.into(), fill.into(), (*picture).into()] {
                    let _ = DeleteObject(thing);
                }
            }
            let _ = DeleteDC(dc);
            picture?;
            ensure!(!pixels.is_empty(), "The keys can't be drawn.");
            Ok(pixels)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tracks() {
        let t = Track(vec![(0, W), (1500, W | LEFT), (40_000, 0)]);
        assert_eq!(t.text(), "0.2,15o.1ky,tpg.0");
        assert_eq!(Track::parse(&t.text()), Some(t.clone()));
        assert!(["", "1", "1.x!", "-1.2", "1.zzzzzzzzz"].iter().all(|b| Track::parse(b).is_none()));
        assert_eq!((t.at(-1), t.at(1499), t.at(1500), t.at(99_999)), (0, W, W | LEFT, 0));
        assert_eq!(t.part(1000, 2000), Some(Track(vec![(0, W), (500, W | LEFT)])));
        assert_eq!(t.part(50_000, 60_000), None);
        assert_eq!(t.paced(2.0).0[1], (750, W | LEFT));
    }

    #[test]
    fn keys_stay_in_the_picture() {
        for (w, h) in [(1920, 1080), (1080, 1920), (320, 180)] {
            for place in Place::ALL {
                assert!(boxes(place, w, h).iter().all(|b| b.2 > 4 && b.3 > 4 && b.0 + b.2 <= w && b.1 + b.3 <= h), "{place:?} {w}x{h}");
            }
        }
    }
}
