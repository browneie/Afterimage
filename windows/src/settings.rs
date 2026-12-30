use crate::{
    blur::Preset,
    media::{Codec, Quality},
};
use anyhow::{Result, bail, ensure};
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, path::{Path, PathBuf}};

#[derive(Clone, PartialEq, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub replay_on: bool,
    pub replay_seconds: i64,
    /// Instant Replay keeps everything on the drive until it's turned off, and saving only bookmarks.
    pub sessions: bool,
    pub fps: u32,
    pub codec: Codec,
    /// The picture is made smaller when the screen is taller than this. 0 keeps the screen's own size.
    pub max_height: u32,
    pub system_sound: bool,
    pub microphone: bool,
    pub quality: Quality,
    /// In Mbps. 0 follows the quality.
    pub bitrate: u32,
    pub effort: Effort,
    pub source: Source,
    /// For some games, by the name of their program.
    pub games: BTreeMap<String, GameVideo>,
    pub pointer: bool,
    /// Notes which keys are held, so a clip can show them.
    pub keys_held: bool,
    /// Also gives each app that makes sound a track of its own.
    pub app_sounds: bool,
    /// Asks what to keep of a game's clips when it closes.
    pub recap: bool,
    /// Gets games' pictures through OBS Studio's hook.
    pub game_capture: bool,
    /// Clips older than this many days are deleted. 0 keeps them.
    pub keep_days: u32,
    /// Where favorites are copied to as well.
    pub backup: Option<PathBuf>,
    /// Not to the Recycle Bin.
    pub delete_for_good: bool,
    /// The clips on a page for phones on the same Wi-Fi.
    pub phone: bool,
    /// What makes the page's address one nobody guesses.
    pub phone_key: String,
    pub blur_presets: Vec<Preset>,
    /// The version of f0e blur that was installed from here. Its installer always calls itself 2.0.
    pub blur_version: String,
    /// Looks for new versions when it starts.
    pub check_updates: bool,
    pub layout: Layout,
    /// The overlay's colour, as 0xRRGGBB.
    pub accent: u32,
    /// How dark it gets behind the overlay, in percent.
    pub dim: u32,
    /// The last version whose news were shown.
    pub seen: String,
    /// The first steps were shown.
    pub welcomed: bool,
    /// Only the ones that were changed.
    pub shortcuts: BTreeMap<Shortcut, Key>,
}

/// How much work the graphics card puts into each picture.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub enum Effort {
    Best,
    Balanced,
    Fastest,
}

/// What's in the picture.
#[derive(Clone, PartialEq, Eq, Default, Debug, Serialize, Deserialize)]
pub enum Source {
    /// The screen the app in front is on.
    #[default]
    Active,
    /// By Windows' name for it. The main screen while it's unplugged.
    Screen(String),
    /// By its program, like "javaw.exe". The whole screen while it isn't open.
    App { key: String, name: String },
}

/// How the overlay is laid out.
#[derive(Clone, Copy, PartialEq, Debug, Serialize, Deserialize)]
pub enum Layout {
    /// The actions beside a player.
    Split,
    /// The same as one solid panel.
    Console,
    /// Everything in one column at the right edge.
    Sidebar,
    /// A bar at the top, with the clips below when they're asked for.
    Classic,
    /// Plain words, with the clips beside them when they're asked for.
    Text,
}

impl Layout {
    pub const ALL: [Self; 5] = [Self::Split, Self::Console, Self::Sidebar, Self::Classic, Self::Text];

    /// Whether the clips are always there.
    pub fn has_clips(self) -> bool {
        !matches!(self, Self::Classic | Self::Text)
    }
}

pub const TEAL: u32 = 0x3CC4B4;

/// Video settings that replace the usual ones while a game is open.
#[derive(Clone, PartialEq, Debug, Serialize, Deserialize)]
pub struct GameVideo {
    pub name: String,
    pub max_height: u32,
    pub fps: u32,
    pub quality: Quality,
    pub bitrate: u32,
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug, Serialize, Deserialize)]
pub enum Shortcut {
    Overlay,
    Settings,
    Save,
    Replay,
    Record,
    Screenshot,
}

impl Shortcut {
    pub const ALL: [Self; 6] = [Self::Overlay, Self::Settings, Self::Save, Self::Replay, Self::Record, Self::Screenshot];

    pub fn title(self) -> &'static str {
        match self {
            Self::Overlay => "Show or hide the overlay",
            Self::Settings => "Open the settings",
            Self::Save => "Save a replay",
            Self::Replay => "Turn Instant Replay on or off",
            Self::Record => "Start or stop recording",
            Self::Screenshot => "Take a screenshot",
        }
    }

    /// Ctrl+Alt with a letter, so they don't clash with the NVIDIA and AMD overlays'.
    fn usual(self) -> Key {
        let letter = match self {
            Self::Overlay => 'Z',
            Self::Settings => 'O',
            Self::Save => 'S',
            Self::Replay => 'I',
            Self::Record => 'R',
            Self::Screenshot => 'P',
        };
        Key { code: letter as u32, modifiers: Key::ALT | Key::CTRL }
    }
}

/// A key as Windows numbers them, with the ones held down with it. Code 0 is no key at all.
#[derive(Clone, Copy, PartialEq, Eq, Default, Debug, Serialize, Deserialize)]
pub struct Key {
    pub code: u32,
    pub modifiers: u32,
}

impl Key {
    pub const ALT: u32 = 1;
    pub const CTRL: u32 = 2;
    pub const SHIFT: u32 = 4;
    pub const WIN: u32 = 8;

    pub fn is_set(self) -> bool {
        self.code != 0
    }

    /// Any other key by itself, or with Shift, would stop working for typing everywhere.
    pub fn allowed(self) -> bool {
        (0x70..=0x87).contains(&self.code) || self.modifiers & !Self::SHIFT != 0
    }

    pub fn name(self) -> String {
        let held = [(Self::CTRL, "Ctrl+"), (Self::ALT, "Alt+"), (Self::SHIFT, "Shift+"), (Self::WIN, "Win+")];
        let held: String = held.iter().filter(|m| self.modifiers & m.0 != 0).map(|m| m.1).collect();
        let key = match self.code {
            0 => return "Not set".into(),
            c @ (0x30..=0x39 | 0x41..=0x5A) => char::from(c as u8).to_string(),
            c @ 0x70..=0x87 => format!("F{}", c - 0x6F),
            c @ 0x60..=0x69 => format!("Num{}", c - 0x60),
            0x08 => "Backspace".into(),
            0x09 => "Tab".into(),
            0x0D => "Enter".into(),
            0x13 => "Pause".into(),
            0x20 => "Space".into(),
            0x21 => "PgUp".into(),
            0x22 => "PgDn".into(),
            0x23 => "End".into(),
            0x24 => "Home".into(),
            0x25 => "Left".into(),
            0x26 => "Up".into(),
            0x27 => "Right".into(),
            0x28 => "Down".into(),
            0x2D => "Insert".into(),
            0x2E => "Delete".into(),
            0x6A => "Num*".into(),
            0x6B => "Num+".into(),
            0x6D => "Num-".into(),
            0x6E => "Num.".into(),
            0x6F => "Num/".into(),
            0x91 => "ScrollLock".into(),
            c => format!("Key {c:02X}"),
        };
        held + &key
    }
}

impl Default for Settings {
    fn default() -> Self {
        Self { replay_on: true, replay_seconds: 120, sessions: false, fps: 60, codec: Codec::H264, max_height: 0, system_sound: true, microphone: false,
            quality: Quality::High,
            bitrate: 0,
            effort: Effort::Best,
            source: Source::Active,
            games: BTreeMap::new(),
            pointer: true,
            keys_held: false,
            app_sounds: false,
            recap: false,
            game_capture: false,
            keep_days: 0,
            backup: None,
            delete_for_good: false,
            phone: false,
            phone_key: String::new(),
            blur_presets: Preset::usual(),
            blur_version: String::new(),
            check_updates: true,
            layout: Layout::Split,
            accent: TEAL,
            dim: 55,
            seen: String::new(),
            welcomed: false,
            shortcuts: BTreeMap::new() }
    }
}

impl Settings {
    /// The defaults when there's no file yet, and when it can't be read.
    pub fn load(path: &Path) -> Self {
        let read = std::fs::read(path).ok().and_then(|d| serde_json::from_slice::<Self>(&d).ok());
        let mut s = read.unwrap_or_default();
        s.replay_seconds = s.replay_seconds.clamp(15, 20 * 60);
        s.fps = s.fps.clamp(24, 360);
        s.bitrate = s.bitrate.min(150);
        (s.accent, s.dim) = (s.accent & 0xFFFFFF, s.dim.min(90));
        for g in s.games.values_mut() {
            (g.fps, g.bitrate) = (g.fps.clamp(24, 360), g.bitrate.min(150));
        }
        s
    }

    /// Keeps the video settings as they are now for this game.
    pub fn keep_for(&mut self, key: String, name: String) {
        let g = GameVideo { name, max_height: self.max_height, fps: self.fps, quality: self.quality, bitrate: self.bitrate };
        self.games.insert(key, g);
    }

    /// These with a game's own video settings in place, if it has any.
    pub fn during(&self, game: Option<&str>) -> Self {
        let mut s = self.clone();
        if let Some(g) = game.and_then(|k| self.games.get(k)) {
            (s.max_height, s.fps, s.quality, s.bitrate) = (g.max_height, g.fps, g.quality, g.bitrate);
        }
        s
    }

    pub fn save(&self, path: &Path) -> Result<()> {
        let new = path.with_extension("new");
        std::fs::write(&new, serde_json::to_vec_pretty(self)?)?;
        Ok(std::fs::rename(new, path)?)
    }

    pub fn key(&self, shortcut: Shortcut) -> Key {
        self.shortcuts.get(&shortcut).copied().unwrap_or(shortcut.usual())
    }

    pub fn keys(&self) -> Vec<(Shortcut, Key)> {
        Shortcut::ALL.iter().map(|&s| (s, self.key(s))).collect()
    }

    /// Fails with what's wrong with this key, in words for the user.
    pub fn set_key(&mut self, shortcut: Shortcut, key: Key) -> Result<()> {
        if key.is_set() {
            ensure!(key.allowed(), "{} needs Ctrl, Alt or Win with it, or it couldn't be used for typing any more.", key.name());
            if let Some((other, _)) = self.keys().into_iter().find(|(s, k)| *s != shortcut && *k == key) {
                bail!("{} is already used here for \"{}\".", key.name(), other.title());
            }
        }
        if key == shortcut.usual() { self.shortcuts.remove(&shortcut) } else { self.shortcuts.insert(shortcut, key) };
        Ok(())
    }

    /// Whether going from `old` to these needs capture to start again. The replay length doesn't.
    pub fn restarts_capture(&self, old: &Self) -> bool {
        Self { replay_on: old.replay_on, replay_seconds: old.replay_seconds, sessions: old.sessions, shortcuts: old.shortcuts.clone(),
            keep_days: old.keep_days,
            backup: old.backup.clone(),
            games: old.games.clone(),
            delete_for_good: old.delete_for_good,
            phone: old.phone,
            phone_key: old.phone_key.clone(),
            blur_presets: old.blur_presets.clone(),
            blur_version: old.blur_version.clone(),
            check_updates: old.check_updates,
            keys_held: old.keys_held,
            recap: old.recap,
            layout: old.layout,
            accent: old.accent,
            dim: old.dim,
            seen: old.seen.clone(),
            welcomed: old.welcomed,
            ..self.clone()
        } != *old
    }
}

/// "1:05", or "1:02:09" from an hour.
pub fn duration(seconds: f64) -> String {
    let s = seconds.max(0.0) as u64;
    let (h, m, s) = (s / 3600, s / 60 % 60, s % 60);
    if h > 0 { format!("{h}:{m:02}:{s:02}") } else { format!("{m}:{s:02}") }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shortcuts_can_be_changed_and_are_kept() {
        let mut s = Settings::default();
        assert_eq!(s.key(Shortcut::Save).name(), "Ctrl+Alt+S");
        let f9 = Key { code: 0x78, modifiers: 0 };
        s.set_key(Shortcut::Save, f9).unwrap();
        assert!(s.set_key(Shortcut::Record, f9).unwrap_err().to_string().contains("Save a replay"));
        assert!(s.set_key(Shortcut::Record, Key { code: 0x41, modifiers: Key::SHIFT }).is_err());
        // Two without a key don't clash.
        s.set_key(Shortcut::Record, Key::default()).unwrap();
        s.set_key(Shortcut::Screenshot, Key::default()).unwrap();
        let read: Settings = serde_json::from_slice(&serde_json::to_vec(&s).unwrap()).unwrap();
        assert!(read == s && read.key(Shortcut::Save).name() == "F9" && !read.key(Shortcut::Record).is_set());
        assert!(!s.restarts_capture(&Settings::default()));
        s.set_key(Shortcut::Save, Shortcut::Save.usual()).unwrap();
        assert!(!s.shortcuts.contains_key(&Shortcut::Save));
    }

    #[test]
    fn settings_survive_a_restart_and_a_broken_file() {
        let path = std::env::temp_dir().join(format!("settings-{}.json", std::process::id()));
        assert_eq!(Settings::load(&path), Settings::default());
        let s = Settings { codec: Codec::Hevc, replay_seconds: 300, microphone: true, ..Default::default() };
        s.save(&path).unwrap();
        assert_eq!(Settings::load(&path), s);
        std::fs::write(&path, r#"{"replay_seconds": 999999, "added_later": 1}"#).unwrap();
        assert_eq!(Settings::load(&path), Settings { replay_seconds: 1200, ..Default::default() });
        std::fs::write(&path, "{").unwrap();
        assert_eq!(Settings::load(&path), Settings::default());
        std::fs::remove_file(&path).unwrap();
    }

    #[test]
    fn only_what_is_captured_restarts_it() {
        let old = Settings::default();
        assert!(!Settings { replay_seconds: 30, replay_on: false, ..old.clone() }.restarts_capture(&old));
        assert!(!Settings { phone: true, phone_key: "x".into(), keep_days: 7, ..old.clone() }.restarts_capture(&old));
        assert!(Settings { fps: 120, ..old.clone() }.restarts_capture(&old));
        assert!(Settings { source: Source::Screen("x".into()), ..old.clone() }.restarts_capture(&old));
        let mut s = Settings { fps: 144, max_height: 720, ..old.clone() };
        s.keep_for("game.exe".into(), "Game".into());
        (s.fps, s.max_height) = (old.fps, old.max_height);
        assert!(!s.restarts_capture(&old) && !s.during(Some("other.exe")).restarts_capture(&old) && !s.during(None).restarts_capture(&old));
        assert!(s.during(Some("game.exe")).restarts_capture(&old) && s.during(Some("game.exe")).fps == 144);
        assert!(Settings { microphone: true, ..old.clone() }.restarts_capture(&old));
    }

    #[test]
    fn durations() {
        assert_eq!((duration(65.9), duration(3729.0), duration(-1.0)), ("1:05".into(), "1:02:09".into(), "0:00".into()));
    }
}
