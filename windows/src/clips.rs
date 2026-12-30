use std::{
    io::Result,
    path::{Path, PathBuf},
    time::{Duration, SystemTime},
};

/// An empty hidden file in the folders made here, so others in the clips folder, like a backup, are never listed or cleaned up.
const MARK: &str = ".afterimage";
/// Folders for what's made from a clip. A game with one of these names gets another.
pub const BLUR: &str = "Blur";
const RESERVED: [&str; 3] = [SESSIONS, BLUR, "Upscaled"];
const KINDS: [&str; 4] = ["Replay ", "Recording ", "Screenshot ", "Session "];
/// Where whole sessions go.
pub const SESSIONS: &str = "Sessions";

/// What's kept with a clip, in small NTFS streams of the file, so it stays when the file is renamed or moved. The same as in the other apps.
pub const GAME: &str = "rewind.game";
pub const FAVORITE: &str = "rewind.favorite";
/// The keys that were held, as an `inputs::Track`.
pub const INPUTS: &str = "rewind.inputs";
/// Its bookmarks, as `logic::parse_marks` reads them.
pub const MARKS: &str = "rewind.marks";

fn stream(path: &Path, key: &str) -> PathBuf {
    let mut p = path.as_os_str().to_owned();
    p.push(":");
    p.push(key);
    p.into()
}

/// None also on drives that can't keep these.
pub fn note(path: &Path, key: &str) -> Option<String> {
    std::fs::read_to_string(stream(path, key)).ok().map(|s| s.trim().to_string()).filter(|s| !s.is_empty())
}

/// Leaves the clip's date alone, which goes by when it was recorded.
pub fn set_note(path: &Path, key: &str, value: Option<&str>) -> Result<()> {
    let modified = std::fs::metadata(path)?.modified()?;
    let note = stream(path, key);
    match value {
        Some(v) => std::fs::write(&note, v)?,
        None if self::note(path, key).is_some() => std::fs::remove_file(&note)?,
        None => return Ok(()),
    }
    std::fs::File::options().write(true).open(path)?.set_modified(modified)
}

/// The clips folder and the ones made in it.
pub fn folders(root: &Path) -> Result<Vec<PathBuf>> {
    let mut all = vec![root.to_path_buf()];
    all.extend(std::fs::read_dir(root)?.flatten().map(|f| f.path()).filter(|p| p.join(MARK).is_file() || p.file_name().is_some_and(|n| n == SESSIONS) && p.is_dir()));
    Ok(all)
}

/// A game's name as one for a folder. None when nothing usable is left of it.
pub fn folder_name(game: &str) -> Option<String> {
    let clean: String = game.chars().map(|c| if c.is_control() || r#"<>:"/\|?*"#.contains(c) { '-' } else { c }).take(80).collect();
    let clean = clean.trim_matches(|c: char| c == '.' || c.is_whitespace());
    // Windows doesn't allow these, also with something after a dot.
    let device = clean.split('.').next().unwrap_or_default().trim().to_uppercase();
    let numbered = ["COM", "LPT"].iter().any(|d| device.strip_prefix(d).is_some_and(|n| n.len() == 1 && n.as_bytes()[0].is_ascii_digit()));
    if clean.is_empty() || numbered || ["CON", "PRN", "AUX", "NUL"].contains(&device.as_str()) {
        return None;
    }
    let reserved = RESERVED.iter().any(|r| r.eq_ignore_ascii_case(clean));
    Some(if reserved { format!("{clean} (game)") } else { clean.into() })
}

/// The folder with this name in the clips folder, made if it isn't there yet. One of the user's own with that name is used, but not marked.
pub fn make_folder(root: &Path, name: Option<&str>) -> Result<PathBuf> {
    let Some(name) = name else {
        std::fs::create_dir_all(root)?;
        return Ok(root.into());
    };
    let folder = root.join(name);
    if !folder.exists() {
        std::fs::create_dir_all(&folder)?;
        let mark = std::fs::File::options().write(true).create_new(true).hidden().open(folder.join(MARK))?;
        drop(mark);
    }
    // Clips in a folder that isn't listed would seem lost.
    Ok(if folder.join(MARK).is_file() { folder } else { root.into() })
}

trait Hidden {
    fn hidden(&mut self) -> &mut Self;
}

impl Hidden for std::fs::OpenOptions {
    fn hidden(&mut self) -> &mut Self {
        #[cfg(windows)]
        std::os::windows::fs::OpenOptionsExt::attributes(self, 2);
        self
    }
}

/// Whether a file still has the name it was given here, date and all. "Replay best clutch" doesn't.
fn auto_named(name: &str) -> bool {
    let date = KINDS.iter().find_map(|k| name.strip_prefix(k)).unwrap_or_default().as_bytes();
    let shape = b"0000-00-00 at 00.00.00";
    date.len() > shape.len() && date.iter().zip(shape).all(|(c, s)| if *s == b'0' { c.is_ascii_digit() } else { c == s })
}

/// Gives a clip another name and says where it is then. None when that changes nothing. What's kept with it goes along.
pub fn rename(path: &Path, name: &str) -> Result<Option<PathBuf>> {
    let old = path.file_stem().unwrap_or_default().to_string_lossy();
    let Some(new) = folder_name(name.trim()).map(|n| n.trim_end_matches(" (game)").to_string()).filter(|n| *n != old) else { return Ok(None) };
    let extension = path.extension().unwrap_or_default().to_string_lossy();
    // Another way of writing the same name in capitals is the same file.
    let taken = |p: &PathBuf| p.exists() && !new.eq_ignore_ascii_case(&old);
    let names = std::iter::once(format!("{new}.{extension}")).chain((2..).map(|n| format!("{new} {n}.{extension}")));
    let to = names.map(|n| path.with_file_name(n)).find(|p| !taken(p)).unwrap();
    std::fs::rename(path, &to)?;
    Ok(Some(to))
}

/// Whether two files have the same content.
fn same(a: &Path, b: &Path) -> Result<bool> {
    use std::io::Read;
    let (mut a, mut b) = (std::fs::File::open(a)?, std::fs::File::open(b)?);
    if a.metadata()?.len() != b.metadata()?.len() {
        return Ok(false);
    }
    let (mut x, mut y) = (vec![0; 1 << 20], vec![0; 1 << 20]);
    loop {
        let n = a.read(&mut x)?;
        if n == 0 {
            return Ok(true);
        }
        b.read_exact(&mut y[..n])?;
        if x[..n] != y[..n] {
            return Ok(false);
        }
    }
}

const UNFINISHED: &str = ".afterimage-backup-";

/// Copies one clip to the backup folder unless it's there already. Gives whether it did. Nothing there is ever changed or deleted.
fn back_up_one(clip: &Path, folder: &Path) -> Result<bool> {
    let stem = clip.file_stem().unwrap_or_default().to_string_lossy().into_owned();
    let extension = clip.extension().unwrap_or_default().to_string_lossy().into_owned();
    let about = std::fs::metadata(clip)?;
    // Reading all of it every time would fetch it back from an online folder. Some drives keep times to two seconds.
    let looks_same = |to: &Path| -> Result<bool> {
        let there = std::fs::metadata(to)?;
        let (a, b) = (there.modified()?, about.modified()?);
        Ok(there.len() == about.len() && a.duration_since(b).or(b.duration_since(a)).is_ok_and(|d| d.as_secs() <= 2))
    };
    let mut to = folder.join(clip.file_name().unwrap_or_default());
    for n in 2.. {
        if !to.exists() {
            break;
        }
        if looks_same(&to)? || same(clip, &to)? {
            return Ok(false);
        }
        to = folder.join(format!("{stem} {n}.{extension}"));
    }
    // Under another name first, so a drive that's pulled out can't leave half a clip that looks whole.
    let part = folder.join(format!("{UNFINISHED}{}", std::process::id()));
    let done = std::fs::copy(clip, &part).and_then(|_| {
        std::fs::File::options().write(true).open(&part)?.set_modified(about.modified()?)?;
        std::fs::rename(&part, &to)
    });
    if done.is_err() {
        let _ = std::fs::remove_file(&part);
    }
    done.map(|()| true)
}

/// Copies these clips to a folder on another drive, or one that's kept online. Gives how many were new there.
pub fn back_up(clips: &[PathBuf], root: &Path, folder: &Path) -> anyhow::Result<usize> {
    static ONE: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _one = ONE.lock().unwrap_or_else(|e| e.into_inner());
    // Never made here: without its drive, that would fill the main one instead.
    anyhow::ensure!(folder.is_dir(), "{} isn't there. Is its drive connected?", folder.display());
    let place = folder.canonicalize()?;
    for ours in folders(root)? {
        anyhow::ensure!(ours.canonicalize()? != place, "That's the folder your clips are in.");
    }
    for f in std::fs::read_dir(folder)?.flatten().filter(|f| f.file_name().to_string_lossy().starts_with(UNFINISHED)) {
        let _ = std::fs::remove_file(f.path());
    }
    let (mut new, mut problem) = (0, None);
    for clip in clips {
        match back_up_one(clip, folder) {
            Ok(copied) => new += copied as usize,
            // The others may still work.
            Err(e) => problem = Some(e),
        }
    }
    problem.map_or(Ok(new), |e| Err(e.into()))
}

/// Clips and screenshots older than `days` that may go: not favorites, and nothing that was renamed or edited since.
pub fn old(root: &Path, days: u32, now: SystemTime) -> Result<Vec<PathBuf>> {
    let mut old = Vec::new();
    let limit = Duration::from_secs(days as u64 * 86_400);
    for file in folders(root)?.iter().flat_map(std::fs::read_dir).flatten().flatten() {
        let path = file.path();
        let ours = path.extension().is_some_and(|e| e == "mp4" || e == "png") && auto_named(&file.file_name().to_string_lossy());
        let Ok(m) = file.metadata() else { continue };
        if !ours || !m.is_file() || note(&path, FAVORITE).is_some() {
            continue;
        }
        // The later of the two, so one that was copied here lately isn't treated as old.
        let date = m.modified()?.max(m.created().unwrap_or(SystemTime::UNIX_EPOCH));
        if now.duration_since(date).is_ok_and(|age| age > limit) {
            old.push(path);
        }
    }
    Ok(old)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn folder(name: &str) -> PathBuf {
        let f = std::env::temp_dir().join(format!("{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&f);
        std::fs::create_dir_all(&f).unwrap();
        f
    }

    #[test]
    fn clips_are_renamed_and_never_over_others() {
        let f = folder("rename");
        let clip = f.join("Replay 2026-01-02 at 03.04.05.mp4");
        std::fs::write(&clip, "a").unwrap();
        std::fs::write(f.join("clutch.mp4"), "b").unwrap();
        assert_eq!(rename(&clip, "Replay 2026-01-02 at 03.04.05").unwrap(), None);
        assert_eq!(rename(&clip, " ../ ").unwrap().unwrap().parent(), Some(f.as_path()), "it can't leave its folder");
        let there = std::fs::read_dir(&f).unwrap().flatten().find(|x| x.file_name() != "clutch.mp4").unwrap().path();
        let new = rename(&there, "clutch").unwrap().unwrap();
        assert_eq!((new.file_name().unwrap().to_str(), std::fs::read_to_string(&new).unwrap()), (Some("clutch 2.mp4"), "a".into()));
        assert_eq!(rename(&new, "Clutch 2").unwrap().unwrap().file_name().unwrap(), "Clutch 2.mp4");
        assert_eq!(std::fs::read_to_string(f.join("clutch.mp4")).unwrap(), "b");
        std::fs::remove_dir_all(f).unwrap();
    }

    #[test]
    fn backups_only_add() {
        let (f, to) = (folder("backup-from"), folder("backup-to"));
        let clip = f.join("a.mp4");
        std::fs::write(&clip, "one").unwrap();
        std::fs::write(to.join("a.mp4"), "another").unwrap();
        std::fs::write(to.join(format!("{UNFINISHED}5")), "half").unwrap();
        let clips = [clip.clone()];
        assert_eq!(back_up(&clips, &f, &to).unwrap(), 1);
        assert_eq!(back_up(&clips, &f, &to).unwrap(), 0, "it's there already");
        let read = |n: &str| std::fs::read_to_string(to.join(n)).unwrap();
        assert_eq!((read("a.mp4").as_str(), read("a 2.mp4").as_str()), ("another", "one"));
        assert_eq!(std::fs::read_dir(&to).unwrap().count(), 2);
        assert!(back_up(&clips, &f, &f).is_err() && back_up(&clips, &f, &f.join("gone")).is_err());
        assert!(!f.join("gone").exists() && clip.exists());
        for d in [f, to] {
            std::fs::remove_dir_all(d).unwrap();
        }
    }

    #[test]
    fn games_become_folder_names() {
        assert_eq!(folder_name("Roblox").as_deref(), Some("Roblox"));
        assert_eq!(folder_name(r#" Half-Life: "2"/.. "#).as_deref(), Some("Half-Life- -2--"));
        assert_eq!(folder_name("blur").as_deref(), Some("blur (game)"));
        assert_eq!((folder_name(".."), folder_name("con.exe"), folder_name("COM7"), folder_name(" ")), (None, None, None, None));
        assert_eq!(folder_name("Company of Heroes").as_deref(), Some("Company of Heroes"));
    }

    #[test]
    fn only_folders_made_here_count() {
        let root = folder("folders");
        std::fs::create_dir(root.join("Backup")).unwrap();
        let game = make_folder(&root, Some("Roblox")).unwrap();
        assert_eq!((make_folder(&root, Some("Roblox")).unwrap(), make_folder(&root, None).unwrap()), (game.clone(), root.clone()));
        assert_eq!(make_folder(&root, Some("Backup")).unwrap(), root);
        assert_eq!(folders(&root).unwrap(), [root.clone(), game]);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn notes_keep_the_date() {
        let root = folder("notes");
        let clip = root.join("a.mp4");
        std::fs::write(&clip, "x").unwrap();
        let day = SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000);
        std::fs::File::options().write(true).open(&clip).unwrap().set_modified(day).unwrap();
        set_note(&clip, GAME, Some("Roblox")).unwrap();
        assert_eq!((note(&clip, GAME).as_deref(), note(&clip, FAVORITE)), (Some("Roblox"), None));
        set_note(&clip, GAME, None).unwrap();
        set_note(&clip, GAME, None).unwrap();
        assert_eq!((note(&clip, GAME), std::fs::metadata(&clip).unwrap().modified().unwrap()), (None, day));
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn only_old_clips_nobody_touched_go() {
        let root = folder("old");
        let game = make_folder(&root, Some("Roblox")).unwrap();
        std::fs::create_dir(root.join("Mine")).unwrap();
        let name = "Replay 2026-01-02 at 03.04.05.mp4";
        let keep = ["Replay best clutch.mp4", "holiday.mp4", "Recording 2026-01-02 at 03.04.05.part", "Mine/Replay 2026-01-02 at 03.04.05.mp4"];
        let go = [root.join(name), game.join(name), root.join("Screenshot 2026-01-02 at 03.04.05 2.png")];
        let favorite = root.join("Replay 2026-01-02 at 03.04.06.mp4");
        for path in keep.iter().map(|k| root.join(k)).chain(go.clone()).chain([favorite.clone()]) {
            std::fs::write(path, "x").unwrap();
        }
        set_note(&favorite, FAVORITE, Some("1")).unwrap();
        let after = |days: u64| SystemTime::now() + Duration::from_secs(days * 86_400 + 60);
        let mut found = old(&root, 7, after(7)).unwrap();
        found.sort();
        let mut go = go.to_vec();
        go.sort();
        assert_eq!(found, go);
        assert!(old(&root, 7, after(6)).unwrap().is_empty());
        std::fs::remove_dir_all(root).unwrap();
    }
}
