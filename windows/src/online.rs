use crate::tool;
use anyhow::{Context, Result, ensure};
use serde::Deserialize;
use std::{
    path::{Path, PathBuf},
    process::Command,
    sync::atomic::AtomicBool,
};

pub const VERSION: &str = env!("CARGO_PKG_VERSION");
const LATEST: &str = "https://api.github.com/repos/browneie/Afterimage/releases/latest";
pub const RELEASES: &str = "https://github.com/browneie/Afterimage/releases/latest";
const SETUPS: &str = "https://github.com/browneie/Afterimage/releases/download/";
const LIST: &str = "https://raw.githubusercontent.com/browneie/afterimage-addons/main/afterimage.json";
/// The only places f0e blur is downloaded from.
const PLACES: [&str; 2] = ["https://github.com/f0e/blur/releases/download/", "https://github.com/browneie/afterimage-addons/releases/download/"];

#[derive(Deserialize, Clone, Debug)]
struct Download {
    url: String,
    sha256: String,
    size: u64,
}

/// One version of f0e blur: where its installer is and what it has to be.
#[derive(Deserialize, Clone, Debug)]
pub struct BlurRelease {
    pub version: String,
    windows: Vec<Download>,
}

/// The version this program was tested with. The list has newer ones.
fn known() -> BlurRelease {
    let url = "https://github.com/f0e/blur/releases/download/v2.45/blur-Windows-Installer-x64.exe".into();
    let sha256 = "fe9c30fefae035c4edb1ef22fea2792e0cf69cccdf952f864f5305a61f40892b".into();
    BlurRelease { version: "2.45".into(), windows: vec![Download { url, sha256, size: 180_252_910 }] }
}

/// "1.10.0" is newer than "1.9.2".
pub fn is_newer(a: &str, b: &str) -> bool {
    let parts = |v: &str| {
        let mut p: Vec<u32> = v.trim_start_matches('v').split('.').map(|n| n.parse().unwrap_or(0)).collect();
        p.resize(p.len().max(4), 0);
        p
    };
    parts(a) > parts(b)
}

/// Windows comes with this one too, since 2018.
fn curl() -> PathBuf {
    match std::env::var_os("SystemRoot") {
        Some(windows) => Path::new(&windows).join("System32").join("curl.exe"),
        None => "/usr/bin/curl".into(),
    }
}

/// Downloads to a file and gives the server's answer, like 200. Only over https. `most` is the largest it may be.
pub fn get(url: &str, to: &Path, most: u64, progress: impl Fn(u64), stop: &AtomicBool) -> Result<u16> {
    ensure!(url.starts_with("https://"), "That isn't a safe address.");
    let mut c = Command::new(curl());
    c.args(["--silent", "--show-error", "--location", "--proto", "=https", "--proto-redir", "=https", "--connect-timeout", "15", "--speed-limit", "1000", "--speed-time", "30"]);
    c.args(["--max-filesize", &most.to_string(), "--user-agent", "Afterimage", "--write-out", "%{http_code}", "--output"]).arg(to).args(["--", url]);
    let wait = || progress(std::fs::metadata(to).map_or(0, |m| m.len()));
    tool::run(&mut c, stop, |_| (), wait).context("Couldn't download. Check your connection")?.trim().parse().context("The server gave no answer")
}

/// A folder for downloads that goes away with this.
struct Folder(PathBuf);

impl Folder {
    fn new() -> Result<Self> {
        static COUNT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        let n = COUNT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let at = std::env::temp_dir().join(format!("Afterimage-download-{}-{n}", std::process::id()));
        std::fs::create_dir_all(&at)?;
        Ok(Self(at))
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn text(url: &str) -> Result<(u16, Vec<u8>)> {
    let folder = Folder::new()?;
    let file = folder.0.join("answer");
    let status = get(url, &file, 5_000_000, |_| (), &AtomicBool::new(false))?;
    Ok((status, std::fs::read(&file).unwrap_or_default()))
}

/// A newer version. `setup`: where its installer is, when it has one for this.
#[derive(Clone, PartialEq, Debug)]
pub struct Release {
    pub version: String,
    pub setup: Option<String>,
    pub size: u64,
}

/// The newest release, when it's newer than this.
pub fn update() -> Result<Option<Release>> {
    let (status, answer) = text(LATEST)?;
    match status {
        200 => newest_release(&answer),
        // There are no releases, or they aren't public.
        404 => Ok(None),
        403 | 429 => anyhow::bail!("GitHub wants a break from being asked. Try again in an hour."),
        _ => anyhow::bail!("GitHub answered {status}."),
    }
}

fn newest_release(answer: &[u8]) -> Result<Option<Release>> {
    #[derive(Deserialize)]
    struct Asset {
        name: String,
        browser_download_url: String,
        size: u64,
    }
    #[derive(Deserialize)]
    struct Newest {
        tag_name: String,
        #[serde(default)]
        assets: Vec<Asset>,
    }
    let newest: Newest = serde_json::from_slice(answer).context("GitHub's answer makes no sense")?;
    let version = newest.tag_name.trim_start_matches('v').to_string();
    if !is_newer(&version, VERSION) {
        return Ok(None);
    }
    let name = format!("Afterimage-{version}-Windows-x64-Setup.exe");
    let setup = newest.assets.into_iter().find(|a| a.name == name && a.browser_download_url.starts_with(SETUPS) && !a.browser_download_url.contains(".."));
    Ok(Some(Release { version, size: setup.as_ref().map_or(0, |a| a.size), setup: setup.map(|a| a.browser_download_url) }))
}

fn listed(answer: &[u8]) -> Result<BlurRelease> {
    #[derive(Deserialize)]
    struct List {
        blur: BlurRelease,
    }
    let blur = serde_json::from_slice::<List>(answer).context("The list of add-ons can't be read")?.blur;
    let fine = |d: &Download| PLACES.iter().any(|p| d.url.starts_with(p)) && !d.url.contains("..") && d.sha256.len() == 64;
    ensure!(blur.windows.len() == 1 && blur.windows.iter().all(fine), "The list of add-ons points somewhere this doesn't download from.");
    Ok(if is_newer(&blur.version, "2.45") { blur } else { known() })
}

pub fn newest_blur() -> Result<BlurRelease> {
    let (status, answer) = text(LIST)?;
    ensure!(status == 200, "The list of add-ons answered {status}.");
    listed(&answer)
}

/// Downloads f0e blur's own installer, checks it's the listed one and runs it. Gives the version.
#[cfg(windows)]
pub fn install_blur(progress: impl Fn(f64), stop: &AtomicBool) -> Result<String> {
    let release = newest_blur().unwrap_or_else(|_| known());
    let from = &release.windows[0];
    let folder = Folder::new()?;
    let file = folder.0.join("blur-setup.exe");
    let status = get(&from.url, &file, from.size + 1, |have| progress(have as f64 / from.size as f64 * 0.95), stop)?;
    ensure!(status == 200, "The download answered {status}.");
    ensure!(sha256(&file)?.eq_ignore_ascii_case(&from.sha256), "The download isn't the blur release on the list. Nothing was installed.");
    ensure!(!stop.load(std::sync::atomic::Ordering::Relaxed), "Stopped");
    progress(0.96);
    let code = crate::system::run_installer(&file, "/SILENT /SUPPRESSMSGBOXES /NORESTART")?;
    ensure!(code == 0 && crate::system::blur().is_some(), "blur's installer didn't finish (it ended with {code}).");
    Ok(release.version)
}

#[cfg(windows)]
pub fn sha256(path: &Path) -> Result<String> {
    use std::io::Read;
    use windows::Win32::Security::Cryptography::*;
    let mut file = std::fs::File::open(path)?;
    let (mut piece, mut sum) = (vec![0; 1 << 20], [0; 32]);
    unsafe {
        let mut hash = BCRYPT_HASH_HANDLE::default();
        BCryptCreateHash(BCRYPT_SHA256_ALG_HANDLE, &mut hash, None, None, 0).ok()?;
        let read = (|| {
            loop {
                match file.read(&mut piece)? {
                    0 => return Ok(BCryptFinishHash(hash, &mut sum, 0).ok()?),
                    n => BCryptHashData(hash, &piece[..n], 0).ok()?,
                }
            }
        })();
        let _ = BCryptDestroyHash(hash);
        read.map_err(|e: anyhow::Error| e.context("Couldn't check the download"))?;
    }
    Ok(sum.iter().map(|b| format!("{b:02x}")).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions() {
        assert!(is_newer("1.10.0", "1.9.2") && is_newer("v2.8.3", "2.8.2") && is_newer("3", "2.9.9.9"));
        assert!(!is_newer("2.8.2", "2.8.2") && !is_newer("2.8", "2.8.0") && !is_newer("x", "0.1"));
        let asset = |url: &str| format!(r#"{{"tag_name":"v99.0.0","assets":[{{"name":"Afterimage-99.0.0-Windows-x64-Setup.exe","size":7,"browser_download_url":"{url}"}}]}}"#);
        let good = format!("{SETUPS}v99.0.0/x.exe");
        let found = |url: &str| newest_release(asset(url).as_bytes()).unwrap().unwrap();
        assert_eq!(found(&good), Release { version: "99.0.0".into(), setup: Some(good.clone()), size: 7 });
        assert_eq!((found("https://example.com/x.exe").setup, found(&format!("{SETUPS}../../x.exe")).setup), (None, None));
        assert_eq!(newest_release(br#"{"tag_name":"v99.0.0"}"#).unwrap().unwrap().setup, None);
        assert_eq!(newest_release(br#"{"tag_name":"v1.0.0"}"#).unwrap(), None);
        assert!(newest_release(b"<html>").is_err());
    }

    #[test]
    fn blur_only_comes_from_its_own_places() {
        let list = |version: &str, url: &str| format!(r#"{{"blur":{{"version":"{version}","windows":[{{"url":"{url}","sha256":"{}","size":5}}]}}}}"#, "a".repeat(64));
        let good = "https://github.com/f0e/blur/releases/download/v9/x.exe";
        assert_eq!(listed(list("9.0", good).as_bytes()).unwrap().windows[0].url, good);
        assert_eq!(listed(list("2.40", good).as_bytes()).unwrap().version, "2.45");
        for bad in ["https://example.com/x.exe", "https://github.com/f0e/blur/releases/download/../../../../x.exe", "http://github.com/f0e/blur/releases/download/x.exe"] {
            assert!(listed(list("9.0", bad).as_bytes()).is_err(), "{bad}");
        }
        assert!(get("http://example.com", Path::new("/dev/null"), 1, |_| (), &AtomicBool::new(false)).is_err());
    }
}
