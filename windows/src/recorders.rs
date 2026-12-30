use crate::{
    logic::Choice,
    media::{Codec, Quality},
    settings::{Key, Settings, Shortcut},
};
use serde_json::Value;
use std::{collections::HashMap, path::Path};

/// Another recorder's settings that this one has too, without the ones it didn't say. None of these programs document where they
/// keep them, so anything that doesn't look right is skipped.
#[derive(Clone, Default, PartialEq, Debug)]
pub struct Recorder {
    pub name: &'static str,
    seconds: Option<i64>,
    fps: Option<u32>,
    height: Option<u32>,
    codec: Option<Codec>,
    quality: Option<Quality>,
    microphone: Option<bool>,
    keys: Vec<(Shortcut, Key)>,
}

/// A value in the registry.
#[derive(Clone)]
pub enum Kept {
    Number(u32),
    Bytes(Vec<u8>),
    Text(String),
}

fn sane(seconds: Option<i64>) -> Option<i64> {
    seconds.filter(|s| (5..=3600).contains(s))
}

fn rate(fps: Option<i64>) -> Option<u32> {
    fps.filter(|f| (10..=1000).contains(f)).map(|f| f as u32)
}

/// Modifiers and one other key.
fn shortcut(keys: &[u32]) -> Option<Key> {
    let mut key = Key::default();
    for &k in keys {
        match k {
            0x11 | 0xA2 | 0xA3 => key.modifiers |= Key::CTRL,
            0x12 | 0xA4 | 0xA5 => key.modifiers |= Key::ALT,
            0x10 | 0xA0 | 0xA1 => key.modifiers |= Key::SHIFT,
            0x5B | 0x5C => key.modifiers |= Key::WIN,
            1..=0xFE if key.code == 0 => key.code = k,
            _ => return None,
        }
    }
    Some(key).filter(|k| k.is_set() && k.allowed())
}

/// The number Windows has for a key with this name. 0 for one it doesn't know.
fn code(name: &str) -> u32 {
    let n = name.to_uppercase();
    let after = |start: &str| n.strip_prefix(start).and_then(|d| d.parse::<u32>().ok());
    match n.as_str() {
        _ if n.len() == 1 && n.as_bytes()[0].is_ascii_alphanumeric() => n.as_bytes()[0] as u32,
        "CTRL" | "CONTROL" => 0x11,
        "ALT" => 0x12,
        "SHIFT" => 0x10,
        "WIN" => 0x5B,
        "INSERT" => 0x2D,
        "DELETE" => 0x2E,
        "HOME" => 0x24,
        "END" => 0x23,
        "PAGEUP" => 0x21,
        "PAGEDOWN" => 0x22,
        "SPACE" => 0x20,
        "PAUSE" => 0x13,
        "PRINT" | "PRINTSCREEN" => 0x2C,
        "SCROLLLOCK" => 0x91,
        _ => match (after("F"), after("NUMPAD").or(after("NUM"))) {
            (Some(f @ 1..=24), _) => 0x6F + f,
            (_, Some(d @ 0..=9)) => 0x60 + d,
            _ => 0,
        },
    }
}

/// Numbers are 32 bits in bytes, shortcuts lists of keys.
pub fn nvidia(value: impl Fn(&str) -> Option<Kept>) -> Recorder {
    let number = |name: &str| match value(name)? {
        Kept::Bytes(b) => Some(u32::from_le_bytes(b.get(..4)?.try_into().ok()?)),
        Kept::Number(n) => Some(n),
        Kept::Text(_) => None,
    };
    let keys = |name: &str| {
        let count = number(&format!("{name}Count")).filter(|n| (1..=5).contains(n))?;
        shortcut(&(0..count).map(|i| number(&format!("{name}{i}")).unwrap_or(0)).collect::<Vec<_>>())
    };
    let found = [(Shortcut::Save, keys("DVRHKey")), (Shortcut::Record, keys("ManualHKey")), (Shortcut::Replay, keys("IRToggleHKey"))];
    Recorder { name: "NVIDIA (ShadowPlay)", seconds: sane(number("DVRBufferLen").map(i64::from)), keys: known(found), ..Default::default() }
}

/// Shortcuts look like "Ctrl+Shift,S".
pub fn amd(value: impl Fn(&str) -> Option<Kept>) -> Recorder {
    let number = |name: &str| match value(name)? {
        Kept::Text(t) => t.parse::<i64>().ok(),
        Kept::Number(n) => Some(n as i64),
        Kept::Bytes(_) => None,
    };
    let keys = |name: &str| match value(name)? {
        Kept::Text(t) if t.len() < 60 => shortcut(&t.split(['+', ',', ' ']).filter(|p| !p.is_empty()).map(|p| code(p).max(0x100 * (code(p) == 0) as u32)).collect::<Vec<_>>()),
        _ => None,
    };
    let found = [(Shortcut::Save, keys("SaveInstantReplayHotkey")), (Shortcut::Record, keys("ToggleDvrRecordingHotkey"))];
    Recorder { name: "AMD Software (Adrenalin)", seconds: sane(number("InstantReplayDuration")), fps: rate(number("FileCustomFrameRate")), keys: known(found), ..Default::default() }
}

/// Its length is in seconds when the unit is 1, else in megabytes.
pub fn game_bar(value: impl Fn(&str) -> Option<Kept>) -> Recorder {
    let number = |name: &str| if let Kept::Number(n) = value(name)? { Some(n as i64) } else { None };
    let seconds = number("HistoricalBufferLength").filter(|_| number("HistoricalBufferLengthUnit") == Some(1));
    Recorder { name: "Xbox Game Bar", seconds: sane(seconds), ..Default::default() }
}

fn known<const N: usize>(keys: [(Shortcut, Option<Key>); N]) -> Vec<(Shortcut, Key)> {
    keys.into_iter().filter_map(|(s, k)| Some((s, k?))).collect()
}

fn text(path: &Path) -> String {
    std::fs::read_to_string(path).unwrap_or_default()
}

fn ini(text: &str) -> HashMap<String, String> {
    let mut section = "";
    let mut all = HashMap::new();
    for line in text.trim_start_matches('\u{feff}').lines().map(str::trim) {
        if let Some(name) = line.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
            section = name;
        } else if let Some((key, value)) = line.split_once('=') {
            all.insert(format!("{section}/{key}"), value.replace(r"\\", r"\"));
        }
    }
    all
}

/// `folder`: where OBS Studio keeps its settings.
pub fn obs(folder: &Path) -> Option<Recorder> {
    // Newer versions keep what's picked in user.ini.
    let picked = ["user.ini", "global.ini"].map(|f| ini(&text(&folder.join(f)))).into_iter().find(|i| i.get("Basic/ProfileDir").is_some_and(|d| !d.is_empty()))?;
    let plain = |name: &&String| !name.is_empty() && !name.contains(['/', '\\', ':']) && !name.starts_with("..");
    let profile = picked.get("Basic/ProfileDir").filter(plain)?;
    let scenes = picked.get("Basic/SceneCollectionFile").filter(plain).map(|s| text(&folder.join("basic").join("scenes").join(format!("{s}.json"))));
    obs_profile(&folder.join("basic").join("profiles").join(profile), "OBS Studio", &scenes.unwrap_or_default())
}

/// Streamlabs is OBS inside, with one profile.
pub fn streamlabs(folder: &Path) -> Option<Recorder> {
    obs_profile(folder, "Streamlabs Desktop", "")
}

fn obs_profile(folder: &Path, name: &'static str, scenes: &str) -> Option<Recorder> {
    let basic = text(&folder.join("basic.ini"));
    let read = |file| serde_json::from_str(&text(&folder.join(file))).unwrap_or(Value::Null);
    (!basic.is_empty()).then(|| Recorder { name, ..obs_settings(&basic, &read("recordEncoder.json"), &read("streamEncoder.json"), scenes) })
}

/// `record` and `stream`: the advanced output's own files for its encoders. `scenes`: the scene collection, which has the microphone.
/// They leave out what's still at its default, so those are here too.
fn obs_settings(profile: &str, record: &Value, stream: &Value, scenes: &str) -> Recorder {
    let ini = ini(profile);
    let get = |key: &str| ini.get(key).map(String::as_str);
    let number = |key: &str| get(key)?.parse::<i64>().ok();
    let advanced = get("Output/Mode") == Some("Advanced");
    let part = if advanced { "AdvOut/" } else { "SimpleOutput/" };
    let of_part = |key: &str| format!("{part}{key}");
    // "Same as the stream" has no recording encoder of its own.
    let own = if advanced { get("AdvOut/RecEncoder").is_some_and(|e| e != "none") } else { get("SimpleOutput/RecQuality").is_some_and(|q| q != "Stream") };
    let codec = get(&of_part(if own { "RecEncoder" } else if advanced { "Encoder" } else { "StreamEncoder" })).unwrap_or_default();
    // OBS's 16 is what it calls "indistinguishable", 23 "high quality".
    let closest = |level: i64| if level <= 17 { Quality::VeryHigh } else if level <= 23 { Quality::High } else { Quality::Medium };
    let quality = if advanced {
        let encoder = if own { record } else { stream };
        match encoder["rate_control"].as_str().unwrap_or("CBR").to_uppercase().as_str() {
            "CRF" => encoder["crf"].as_i64().map(closest),
            "CQP" => Some(closest(encoder["cqp"].as_i64().unwrap_or(20))),
            _ => None,
        }
    } else {
        match get("SimpleOutput/RecQuality") {
            Some("Small") => Some(Quality::High),
            Some("HQ") => Some(Quality::VeryHigh),
            Some("Lossless") => Some(Quality::Ultra),
            _ => None,
        }
    };
    let fps = match number("Video/FPSType") {
        Some(1) => number("Video/FPSInt"),
        Some(2) => number("Video/FPSNum").zip(number("Video/FPSDen").filter(|d| *d > 0)).map(|(n, d)| (n as f64 / d as f64).round() as i64),
        _ => get("Video/FPSCommon").unwrap_or("30").split(' ').next().and_then(|f| f.parse::<f64>().ok()).map(|f| f.round() as i64),
    };
    let height = match (number("Video/OutputCY"), number("Video/BaseCY")) {
        (Some(h @ (720 | 1080 | 1440)), _) => Some(h as u32),
        (Some(h), Some(screen)) if h > 0 && h == screen => Some(0),
        _ => None,
    };
    let codec = match codec {
        c if c.is_empty() => None,
        c if c.contains("av1") => Some(Codec::Av1),
        c if c.contains("hevc") || c.contains("265") => Some(Codec::Hevc),
        _ => Some(Codec::H264),
    };
    let seconds = number(&of_part("RecRBTime")).or((get(&of_part("RecRB")) == Some("true")).then_some(20));
    let keys = [(Shortcut::Save, obs_key(get("Hotkeys/ReplayBuffer"), "ReplayBuffer.Save")), (Shortcut::Record, obs_key(get("Hotkeys/OBSBasic.StartRecording"), "bindings"))];
    Recorder { name: "OBS Studio", seconds: sane(seconds), fps: rate(fps), height, codec, quality, microphone: microphone(scenes), keys: known(keys) }
}

fn microphone(scenes: &str) -> Option<bool> {
    let all: Value = serde_json::from_str(scenes).ok()?;
    let on = |n: usize| all.get(format!("AuxAudioDevice{n}")).is_some_and(|m| m.is_object() && m["muted"] != true && m["settings"]["device_id"] != "disabled");
    all.is_object().then(|| (1..=4).any(on))
}

/// {"bindings":[{"alt":true,"key":"OBS_KEY_F10"}]}
fn obs_key(json: Option<&str>, list: &str) -> Option<Key> {
    let all: Value = serde_json::from_str(json?).ok()?;
    let one = all.get(list)?.get(0)?;
    let mut keys: Vec<_> = [("control", 0x11), ("alt", 0x12), ("shift", 0x10), ("command", 0x5B)].into_iter().filter(|m| one[m.0] == true).map(|m| m.1).collect();
    keys.push(code(one["key"].as_str()?.strip_prefix("OBS_KEY_")?));
    shortcut(&keys)
}

/// The one that's offered here and closest.
fn nearest(choice: Choice, wanted: f64, of: impl Fn(&Settings) -> f64) -> usize {
    let value = |i: usize| {
        let mut s = Settings::default();
        choice.pick(&mut s, i);
        of(&s)
    };
    (0..choice.labels().len()).min_by(|a, b| (value(*a) - wanted).abs().total_cmp(&(value(*b) - wanted).abs())).unwrap_or(0)
}

impl Recorder {
    /// Whether there's nothing to take over.
    pub fn is_empty(&self) -> bool {
        *self == Self { name: self.name, ..Default::default() }
    }

    /// Takes over what it says, and gives a line about each.
    pub fn apply(&self, s: &mut Settings) -> Vec<String> {
        let mut picks = Vec::new();
        if let Some(n) = self.seconds {
            picks.push((Choice::Length, nearest(Choice::Length, n as f64, |s| s.replay_seconds as f64)));
        }
        if let Some(f) = self.fps {
            picks.push((Choice::Rate, nearest(Choice::Rate, f as f64, |s| s.fps as f64)));
        }
        if let Some(h) = self.height {
            picks.push((Choice::Height, nearest(Choice::Height, h as f64, |s| s.max_height as f64)));
        }
        if let Some(c) = self.codec {
            picks.push((Choice::Codec, c as usize));
        }
        if let Some(q) = self.quality {
            picks.push((Choice::Quality, q as usize));
        }
        let mut said = Vec::new();
        for (choice, i) in picks {
            choice.pick(s, i);
            said.push(format!("{}: {}", choice.title(), choice.labels()[i]));
        }
        if let Some(on) = self.microphone {
            s.microphone = on;
            said.push(format!("Microphone: {}", if on { "On" } else { "Off" }));
        }
        for (shortcut, key) in &self.keys {
            // One that another action has already stays there.
            if s.set_key(*shortcut, *key).is_ok() {
                said.push(format!("{}: {}", shortcut.title(), key.name()));
            }
        }
        said
    }
}

/// The ones on this PC.
#[cfg(windows)]
pub fn find() -> Vec<Recorder> {
    use crate::system::kept;
    let data = std::env::var_os("APPDATA").map(std::path::PathBuf::from);
    let data = |name: &str| data.as_ref().map(|d| d.join(name));
    let all = [
        data("obs-studio").and_then(|f| obs(&f)),
        data("slobs-client").and_then(|f| streamlabs(&f)),
        Some(nvidia(|n| kept(r"Software\NVIDIA Corporation\Global\ShadowPlay\NVSPCAPS", n))),
        Some(amd(|n| kept(r"Software\AMD\DVR", n))),
        Some(game_bar(|n| kept(r"Software\Microsoft\Windows\CurrentVersion\GameDVR", n))),
    ];
    all.into_iter().flatten().filter(|r| !r.is_empty()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn obs_is_understood() {
        let simple = "\u{feff}[Output]\r\nMode=Simple\r\n[SimpleOutput]\r\nRecQuality=HQ\r\nRecEncoder=nvenc_hevc\r\nRecRB=true\r\nRecRBTime=90\r\n[Video]\r\nFPSCommon=59.94\r\nOutputCY=1080\r\nBaseCY=1440\r\n[Hotkeys]\r\nReplayBuffer={\"ReplayBuffer.Save\":[{\"alt\":true,\"key\":\"OBS_KEY_F10\"}]}\r\n";
        let scenes = r#"{"AuxAudioDevice1":{"muted":false,"settings":{"device_id":"default"}}}"#;
        let r = obs_settings(simple, &Value::Null, &Value::Null, scenes);
        let mut s = Settings::default();
        let said = r.apply(&mut s);
        assert_eq!((s.replay_seconds, s.fps, s.codec, s.max_height, s.quality, s.microphone), (60, 60, Codec::Hevc, 1080, Quality::VeryHigh, true));
        assert_eq!(s.key(Shortcut::Save).name(), "Alt+F10");
        assert_eq!(said.len(), 7, "{said:?}");

        let advanced = "[Output]\nMode=Advanced\n[AdvOut]\nRecEncoder=jim_av1_nvenc\n[Video]\nFPSType=2\nFPSNum=240000\nFPSDen=1001\nOutputCY=1440\nBaseCY=1440\n";
        let r = obs_settings(advanced, &json!({"rate_control": "CQP", "cqp": 28}), &Value::Null, r#"{"AuxAudioDevice1":{"muted":true}}"#);
        assert_eq!((r.fps, r.codec, r.quality, r.height, r.microphone, r.seconds), (Some(240), Some(Codec::Av1), Some(Quality::Medium), Some(1440), Some(false), None));
        // An empty profile says 30 fps, OBS's default, and nothing else.
        assert_eq!(obs_settings("", &Value::Null, &Value::Null, ""), Recorder { name: "OBS Studio", fps: Some(30), ..Default::default() });
    }

    #[test]
    fn obs_folders_are_read_and_tricks_arent_followed() {
        let folder = std::env::temp_dir().join(format!("afterimage-test-obs-{}", std::process::id()));
        std::fs::create_dir_all(folder.join("basic/profiles/Mine")).unwrap();
        std::fs::write(folder.join("basic/profiles/Mine/basic.ini"), "[Video]\nFPSCommon=60\n").unwrap();
        std::fs::write(folder.join("user.ini"), "[Basic]\nProfileDir=Mine\nSceneCollectionFile=../../secret\n").unwrap();
        assert_eq!(obs(&folder).unwrap().fps, Some(60));
        std::fs::write(folder.join("user.ini"), "[Basic]\nProfileDir=../profiles/Mine\n").unwrap();
        assert!(obs(&folder).is_none() && streamlabs(&folder).is_none());
        std::fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn graphics_card_recorders_are_understood() {
        let bytes = |n: u32| Some(Kept::Bytes(n.to_le_bytes().to_vec()));
        let r = nvidia(|name| match name {
            "DVRBufferLen" => bytes(300),
            "DVRHKeyCount" => bytes(2),
            "DVRHKey0" => bytes(0xA4),
            "DVRHKey1" => bytes(0x79),
            "ManualHKeyCount" => bytes(9),
            _ => None,
        });
        assert_eq!((r.seconds, r.keys.clone()), (Some(300), vec![(Shortcut::Save, Key { code: 0x79, modifiers: Key::ALT })]));
        let r = amd(|name| match name {
            "InstantReplayDuration" => Some(Kept::Text("45".into())),
            "SaveInstantReplayHotkey" => Some(Kept::Text("Ctrl+Shift,S".into())),
            "ToggleDvrRecordingHotkey" => Some(Kept::Text("Ctrl+Nonsense".into())),
            _ => None,
        });
        assert_eq!((r.seconds, r.keys.clone()), (Some(45), vec![(Shortcut::Save, Key { code: 0x53, modifiers: Key::CTRL | Key::SHIFT })]));
        let bar = |unit| game_bar(move |name| Some(Kept::Number(if name == "HistoricalBufferLength" { 30 } else { unit })));
        assert_eq!((bar(1).seconds, bar(0).is_empty(), nvidia(|_| None).is_empty()), (Some(30), true, true));
        // A key by itself would stop working for typing.
        assert_eq!((shortcut(&[0x53]), shortcut(&[0x78]).map(|k| k.name())), (None, Some("F9".into())));
    }
}
