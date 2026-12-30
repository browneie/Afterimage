//! Puts a newer version in place of this one: checks that the installer comes from the same people, then lets it do the rest.
use crate::{online, system};
use anyhow::{Context, Result, ensure};
use std::{
    path::{Path, PathBuf},
    sync::atomic::AtomicBool,
};
use windows::{
    Win32::{
        Foundation::{CERT_E_UNTRUSTEDROOT, HWND},
        Security::{Cryptography::*, WinTrust::*},
        Storage::FileSystem::{GetFileVersionInfoSizeW, GetFileVersionInfoW, VS_FIXEDFILEINFO, VerQueryValueW},
        System::Registry::*,
    },
    core::{HSTRING, PCWSTR, w},
};

/// The same as `AppId` in installer/Afterimage.iss.
const UNINSTALL: &str = r"Software\Microsoft\Windows\CurrentVersion\Uninstall\{5C82EE1B-8C86-4157-966F-0F973D4C317F}_is1";
const FOLDER: &str = "Afterimage-update-";

/// Whether Setup put this copy where it is. It can't replace one from a zip.
pub fn installed() -> bool {
    let here = std::env::current_exe().ok().and_then(|e| Some(e.parent()?.to_string_lossy().to_lowercase()));
    match (system::kept(UNINSTALL, "InstallLocation"), here) {
        (Some(crate::recorders::Kept::Text(folder)), Some(here)) => folder.trim_end_matches('\\').to_lowercase() == here,
        _ => false,
    }
}

/// Who signed a file, as the SHA-1 of the certificate. An error when it isn't signed or was changed afterwards.
fn signer(file: &Path) -> Result<[u8; 20]> {
    let path = HSTRING::from(file);
    let mut info = WINTRUST_FILE_INFO { cbStruct: size_of::<WINTRUST_FILE_INFO>() as u32, pcwszFilePath: PCWSTR(path.as_ptr()), ..Default::default() };
    let mut data = WINTRUST_DATA {
        cbStruct: size_of::<WINTRUST_DATA>() as u32,
        dwUIChoice: WTD_UI_NONE,
        fdwRevocationChecks: WTD_REVOKE_NONE,
        dwUnionChoice: WTD_CHOICE_FILE,
        Anonymous: WINTRUST_DATA_0 { pFile: &mut info },
        dwStateAction: WTD_STATEACTION_VERIFY,
        dwProvFlags: WTD_CACHE_ONLY_URL_RETRIEVAL,
        ..Default::default()
    };
    let mut action = WINTRUST_ACTION_GENERIC_VERIFY_V2;
    let nobody = HWND(-1isize as _);
    unsafe {
        let answer = WinVerifyTrust(nobody, &mut action, &mut data as *mut _ as _);
        let hash = (|| {
            // Windows doesn't know who gave out this certificate, which is fine: whose it is gets compared.
            ensure!(answer == 0 || answer == CERT_E_UNTRUSTEDROOT.0, "it isn't signed, or was changed (0x{answer:08X})");
            let state = WTHelperProvDataFromStateData(data.hWVTStateData);
            ensure!(!state.is_null(), "its signature can't be read");
            let signer = WTHelperGetProvSignerFromChain(state, 0, false, 0);
            ensure!(!signer.is_null(), "it has no signer");
            let certificate = WTHelperGetProvCertFromChain(signer, 0);
            ensure!(!certificate.is_null(), "its signer has no certificate");
            let (mut hash, mut size) = ([0; 20], 20);
            CertGetCertificateContextProperty((*certificate).pCert, CERT_SHA1_HASH_PROP_ID, Some(hash.as_mut_ptr() as _), &mut size)?;
            ensure!(size == 20, "its certificate can't be read");
            Ok(hash)
        })();
        data.dwStateAction = WTD_STATEACTION_CLOSE;
        WinVerifyTrust(nobody, &mut action, &mut data as *mut _ as _);
        hash
    }
}

/// The version in a file's own details, like 1.0.0.
fn version_of(file: &Path) -> Result<String> {
    let path = HSTRING::from(file);
    unsafe {
        let mut details = vec![0u8; GetFileVersionInfoSizeW(&path, None) as usize];
        GetFileVersionInfoW(&path, None, details.len() as u32, details.as_mut_ptr() as _)?;
        let (mut at, mut size) = (std::ptr::null_mut(), 0);
        ensure!(VerQueryValueW(details.as_ptr() as _, w!("\\"), &mut at, &mut size).as_bool() && size as usize >= size_of::<VS_FIXEDFILEINFO>(), "it has no version");
        let v = std::ptr::read_unaligned(at as *const VS_FIXEDFILEINFO);
        Ok(format!("{}.{}.{}", v.dwFileVersionMS >> 16, v.dwFileVersionMS & 0xFFFF, v.dwFileVersionLS >> 16))
    }
}

/// Signed by whoever signed this copy, whole, and the version it should be, so an old one can't be passed off as new.
pub fn check(setup: &Path, version: &str) -> Result<()> {
    let mine = signer(&std::env::current_exe()?).context("This copy isn't signed, so it can't check updates")?;
    let theirs = signer(setup).context("The download can't be trusted, so nothing was installed")?;
    ensure!(mine == theirs, "The download isn't signed by Afterimage's developer. Nothing was installed.");
    let found = version_of(setup).context("The download can't be read")?;
    ensure!(found == version, "The download is version {found} instead of {version}. Nothing was installed.");
    ensure!(online::is_newer(version, online::VERSION), "Version {version} isn't newer than this one.");
    Ok(())
}

/// Downloads and checks the installer. Its folder stays, as it runs from there after this ends.
pub fn download(new: &online::Release, progress: impl Fn(f64), stop: &AtomicBool) -> Result<PathBuf> {
    let url = new.setup.as_deref().with_context(|| format!("Afterimage {} is out, but not for Windows yet.", new.version))?;
    let folder = std::env::temp_dir().join(format!("{FOLDER}{}-{}", std::process::id(), system::now()));
    std::fs::create_dir(&folder)?;
    let file = folder.join("Setup.exe");
    let got = (|| {
        let status = online::get(url, &file, 500_000_000, |have| progress((have as f64 / new.size.max(1) as f64).min(1.0)), stop)?;
        ensure!(status == 200, "The download answered {status}.");
        check(&file, &new.version)
    })();
    if got.is_err() {
        let _ = std::fs::remove_dir_all(&folder);
    }
    got.map(|()| file)
}

/// Setup closes this program, replaces it and opens it again.
pub fn start(setup: &Path) -> Result<()> {
    std::process::Command::new(setup).args(["/VERYSILENT", "/SUPPRESSMSGBOXES", "/NORESTART", "/RELAUNCH=1"]).spawn().context("The installer didn't start")?;
    Ok(())
}

/// Installers from earlier updates, which were still running when this program was opened again.
pub fn clean_up() {
    let old = |e: &std::fs::DirEntry| {
        let age = e.metadata().and_then(|m| m.modified()).ok().and_then(|t| t.elapsed().ok());
        e.file_name().to_string_lossy().starts_with(FOLDER) && age.is_some_and(|a| a.as_secs() > 3600)
    };
    for e in std::fs::read_dir(std::env::temp_dir()).into_iter().flatten().flatten().filter(old) {
        let _ = std::fs::remove_dir_all(e.path());
    }
}

const RUN: PCWSTR = w!(r"Software\Microsoft\Windows\CurrentVersion\Run");
const NAME: PCWSTR = w!("Afterimage");

fn run_line() -> Result<String> {
    Ok(format!("\"{}\" --quiet", std::env::current_exe()?.display()))
}

/// Whether Windows opens this copy when it starts.
pub fn starts_with_windows() -> bool {
    let kept = system::kept(r"Software\Microsoft\Windows\CurrentVersion\Run", "Afterimage");
    matches!((kept, run_line()), (Some(crate::recorders::Kept::Text(line)), Ok(mine)) if line.eq_ignore_ascii_case(&mine))
}

pub fn start_with_windows(on: bool) -> Result<()> {
    unsafe {
        if on {
            let line: Vec<u16> = run_line()?.encode_utf16().chain([0]).collect();
            RegSetKeyValueW(HKEY_CURRENT_USER, RUN, NAME, REG_SZ.0, Some(line.as_ptr() as _), line.len() as u32 * 2).ok()?;
        } else {
            RegDeleteKeyValueW(HKEY_CURRENT_USER, RUN, NAME).ok()?;
        }
    }
    Ok(())
}

/// `--update-from <setup> <version>`: what the button does, with a file that's here already. GitHub's machines test updating with it.
pub fn from_file(setup: &Path, version: &str) -> Result<()> {
    ensure!(installed(), "This copy wasn't installed with Setup.");
    check(setup, version)?;
    start(setup)
}
