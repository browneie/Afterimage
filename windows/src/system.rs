use crate::{
    queue::QUEUE,
    recorders::Kept,
    settings::{Key, Shortcut},
};
use anyhow::{Context, Result, ensure};
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::{
        Mutex, OnceLock,
        atomic::{AtomicIsize, Ordering::Relaxed},
        mpsc::{Sender, channel},
    },
};
use windows::{
    Win32::{
        Storage::FileSystem::{GetDiskFreeSpaceExW, GetFileVersionInfoSizeW, GetFileVersionInfoW, VerQueryValueW},
        Foundation::{ERROR_ALREADY_EXISTS, E_ABORT, GetLastError, HANDLE, HWND, LPARAM, LRESULT, POINT, RECT, WAIT_OBJECT_0, WPARAM},
        Graphics::{
            Dwm::{DWMWA_CLOAKED, DwmGetWindowAttribute},
            Gdi::*,
        },
        System::{
            Com::{CLSCTX_ALL, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree},
            Diagnostics::ToolHelp::{CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS},
            Performance::{QueryPerformanceCounter, QueryPerformanceFrequency},
            Registry::{REG_BINARY, REG_DWORD, REG_SZ, REG_VALUE_TYPE, RRF_RT_ANY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, RRF_RT_REG_SZ, RRF_SUBKEY_WOW6432KEY, RRF_SUBKEY_WOW6464KEY, RegGetValueW},
            SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX},
            Threading::{AttachThreadInput, CreateEventW, GetCurrentThreadId, GetExitCodeProcess, INFINITE, IsWow64Process, OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW, SetEvent, WaitForSingleObject},
        },
        UI::{
            Input::KeyboardAndMouse::*,
            Shell::*,
            WindowsAndMessaging::*,
        },
    },
    core::{HRESULT, HSTRING, Owned, PCWSTR, PWSTR, Ref, implement, w},
};

/// The app in front by its name, for the clips made now. While the overlay is in front, the one that was before it.
pub fn front_app() -> Option<String> {
    static BEFORE: Mutex<Option<String>> = Mutex::new(None);
    let mut before = BEFORE.lock().unwrap();
    let mut id = 0;
    unsafe { GetWindowThreadProcessId(GetForegroundWindow(), Some(&mut id)) };
    if id != std::process::id() {
        *before = unsafe { app_name(GetForegroundWindow(), id) }.ok().flatten();
    }
    before.clone()
}

pub fn program(id: u32) -> Result<PathBuf> {
    unsafe {
        let process = Owned::new(OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, id)?);
        let mut buffer = [0u16; 1024];
        let mut length = buffer.len() as u32;
        QueryFullProcessImageNameW(*process, PROCESS_NAME_WIN32, PWSTR(buffer.as_mut_ptr()), &mut length)?;
        Ok(PathBuf::from(String::from_utf16_lossy(&buffer[..length as usize])))
    }
}

/// An open app. `key` is its program's name in small letters, which stays the same.
#[derive(Clone, PartialEq, Debug)]
pub struct AppWindow {
    pub key: String,
    pub name: String,
    pub window: isize,
}

/// Every running program: which one started it, and its file's name.
pub fn programs() -> HashMap<u32, (u32, String)> {
    let mut found = HashMap::new();
    unsafe {
        let Ok(list) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else { return found };
        let list = Owned::new(list);
        let mut entry = PROCESSENTRY32W { dwSize: size_of::<PROCESSENTRY32W>() as u32, ..Default::default() };
        let mut more = Process32FirstW(*list, &mut entry).is_ok();
        while more {
            let length = entry.szExeFile.iter().position(|c| *c == 0).unwrap_or(entry.szExeFile.len());
            found.insert(entry.th32ProcessID, (entry.th32ParentProcessID, String::from_utf16_lossy(&entry.szExeFile[..length])));
            more = Process32NextW(*list, &mut entry).is_ok();
        }
    }
    found
}

pub fn is_32_bit(id: u32) -> Result<bool> {
    unsafe {
        let process = Owned::new(OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, id)?);
        let mut small = windows::core::BOOL::default();
        IsWow64Process(*process, &mut small)?;
        Ok(small.as_bool())
    }
}

pub fn process_of(window: isize) -> u32 {
    let mut id = 0;
    unsafe { GetWindowThreadProcessId(HWND(window as _), Some(&mut id)) };
    id
}

pub fn is_running(id: u32) -> bool {
    unsafe {
        let Ok(process) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, id) else { return false };
        let (process, mut code) = (Owned::new(process), 0);
        // 259 is what Windows says while it runs.
        GetExitCodeProcess(*process, &mut code).is_ok() && code == 259
    }
}

/// What an app calls itself, by its process.
pub fn program_name(id: u32) -> Option<String> {
    unsafe { app_name(HWND::default(), id) }.ok().flatten().or_else(|| Some(program(id).ok()?.file_stem()?.to_string_lossy().into_owned()))
}

/// None for this program, and Windows' own like the desktop.
pub fn app_of(window: HWND) -> Option<AppWindow> {
    let mut id = 0;
    unsafe { GetWindowThreadProcessId(window, Some(&mut id)) };
    if id == 0 || id == std::process::id() {
        return None;
    }
    let name = unsafe { app_name(window, id) }.ok()??;
    let key = program(id).ok()?.file_name()?.to_string_lossy().to_lowercase();
    Some(AppWindow { key, name, window: window.0 as isize })
}

/// Whether this program is in front, or Afterimage over it.
pub fn in_front(id: u32) -> bool {
    let front = process_of(unsafe { GetForegroundWindow() }.0 as isize);
    front == id || front == std::process::id()
}

pub fn app_in_front() -> Option<AppWindow> {
    app_of(unsafe { GetForegroundWindow() })
}

/// Whether the app in front fills its screen. Windows doesn't say what's a game.
pub fn game_in_front() -> bool {
    let window = unsafe { GetForegroundWindow() };
    fills_screen(window) && app_of(window).is_some_and(|a| a.key != "explorer.exe")
}

pub fn fills_screen(window: HWND) -> bool {
    unsafe {
        let (mut r, mut m) = (RECT::default(), MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() });
        let known = GetWindowRect(window, &mut r).is_ok() && GetMonitorInfoW(MonitorFromWindow(window, MONITOR_DEFAULTTONEAREST), &mut m).as_bool();
        let all = m.rcMonitor;
        known && r.left <= all.left && r.top <= all.top && r.right >= all.right && r.bottom >= all.bottom
    }
}

/// The windows someone would call an app, the biggest of each program first. Minimized ones count as small.
pub fn apps() -> Vec<AppWindow> {
    unsafe extern "system" fn add(window: HWND, list: LPARAM) -> windows::core::BOOL {
        let list = unsafe { &mut *(list.0 as *mut Vec<(i64, HWND)>) };
        unsafe {
            let mut hidden = 0u32;
            let _ = DwmGetWindowAttribute(window, DWMWA_CLOAKED, &raw mut hidden as _, 4);
            let tool = GetWindowLongPtrW(window, GWL_EXSTYLE) as u32 & WS_EX_TOOLWINDOW.0 != 0;
            if IsWindowVisible(window).as_bool() && hidden == 0 && !tool && GetWindow(window, GW_OWNER).is_err() {
                let mut r = RECT::default();
                let _ = GetWindowRect(window, &mut r);
                let (w, h) = ((r.right - r.left) as i64, (r.bottom - r.top) as i64);
                if IsIconic(window).as_bool() {
                    list.push((0, window));
                } else if w > 50 && h > 50 {
                    list.push((w * h, window));
                }
            }
        }
        true.into()
    }
    let mut found: Vec<(i64, HWND)> = Vec::new();
    let _ = unsafe { EnumWindows(Some(add), LPARAM(&raw mut found as isize)) };
    found.sort_by_key(|f| -f.0);
    let mut apps: Vec<AppWindow> = Vec::new();
    for app in found.into_iter().filter_map(|f| app_of(f.1)) {
        if !apps.iter().any(|a| a.key == app.key) {
            apps.push(app);
        }
    }
    apps
}

pub fn is_open(window: isize) -> bool {
    unsafe { IsWindow(Some(HWND(window as _))).as_bool() }
}

pub fn is_minimized(window: isize) -> bool {
    unsafe { IsIconic(HWND(window as _)).as_bool() }
}

/// Every screen: Windows' name for it and one to show.
pub fn screens() -> Vec<(HMONITOR, String, String)> {
    unsafe extern "system" fn add(m: HMONITOR, _: HDC, _: *mut RECT, list: LPARAM) -> windows::core::BOOL {
        unsafe { &mut *(list.0 as *mut Vec<HMONITOR>) }.push(m);
        true.into()
    }
    let mut all: Vec<HMONITOR> = Vec::new();
    let _ = unsafe { EnumDisplayMonitors(None, None, Some(add), LPARAM(&raw mut all as isize)) };
    all.into_iter()
        .map(|m| {
            let mut i = MONITORINFOEXW::default();
            i.monitorInfo.cbSize = size_of::<MONITORINFOEXW>() as u32;
            let _ = unsafe { GetMonitorInfoW(m, &raw mut i as *mut MONITORINFO) };
            let id = String::from_utf16_lossy(&i.szDevice).trim_end_matches('\0').to_string();
            let number: String = id.chars().filter(char::is_ascii_digit).collect();
            let (_, _, w, h) = monitor_area(m);
            (m, id, format!("Screen {number} ({w} x {h})"))
        })
        .collect()
}

unsafe fn app_name(window: HWND, id: u32) -> Result<Option<String>> {
    unsafe {
        let path = program(id)?;
        let mut buffer = [0u16; 1024];
        let file = path.file_stem().unwrap_or_default().to_string_lossy().to_lowercase();
        // Windows' own: the desktop, the Start menu, the lock screen.
        let own = ["explorer", "shellexperiencehost", "startmenuexperiencehost", "searchhost", "lockapp", "applicationframehost", "textinputhost"];
        if own.contains(&file.as_str()) {
            return Ok(None);
        }
        let title = GetWindowTextW(window, &mut buffer);
        let title = String::from_utf16_lossy(&buffer[..title as usize]);
        // Minecraft runs in Java, which has a name that says nothing.
        if file == "javaw" || file == "java" {
            return Ok(Some(if title.starts_with("Minecraft") { "Minecraft".into() } else { title }).filter(|t| !t.trim().is_empty()));
        }
        let name = described(&path).unwrap_or_else(|| path.file_stem().unwrap_or_default().to_string_lossy().into_owned());
        Ok(Some(name.trim().to_string()).filter(|n| !n.is_empty()))
    }
}

/// What a program calls itself.
fn described(path: &Path) -> Option<String> {
    unsafe {
        let path = HSTRING::from(path);
        let size = GetFileVersionInfoSizeW(&path, None);
        let mut info = vec![0u8; size as usize];
        GetFileVersionInfoW(&path, None, size, info.as_mut_ptr() as _).ok()?;
        let (mut at, mut length) = (std::ptr::null_mut(), 0);
        VerQueryValueW(info.as_ptr() as _, w!(r"\VarFileInfo\Translation"), &mut at, &mut length).ok().ok()?;
        if length < 4 {
            return None;
        }
        let [language, page] = *(at as *const [u16; 2]);
        let key = HSTRING::from(format!(r"\StringFileInfo\{language:04x}{page:04x}\FileDescription"));
        VerQueryValueW(info.as_ptr() as _, &key, &mut at, &mut length).ok().ok()?;
        let text = std::slice::from_raw_parts(at as *const u16, length as usize);
        Some(String::from_utf16_lossy(text).trim_end_matches('\0').trim().to_string()).filter(|t| !t.is_empty())
    }
}

/// The screen the app in front is on.
pub fn active_monitor() -> HMONITOR {
    unsafe { MonitorFromWindow(GetForegroundWindow(), MONITOR_DEFAULTTOPRIMARY) }
}

pub fn main_monitor() -> HMONITOR {
    unsafe { MonitorFromPoint(POINT::default(), MONITOR_DEFAULTTOPRIMARY) }
}

pub fn monitor_area(m: HMONITOR) -> (i32, i32, i32, i32) {
    let mut i = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
    let _ = unsafe { GetMonitorInfoW(m, &mut i) };
    let r = i.rcMonitor;
    (r.left, r.top, r.right - r.left, r.bottom - r.top)
}

pub fn refresh_rate(m: HMONITOR) -> u32 {
    unsafe {
        let mut i = MONITORINFOEXW::default();
        i.monitorInfo.cbSize = size_of::<MONITORINFOEXW>() as u32;
        let _ = GetMonitorInfoW(m, &raw mut i as *mut MONITORINFO);
        let mut mode = DEVMODEW { dmSize: size_of::<DEVMODEW>() as u16, ..Default::default() };
        let _ = EnumDisplaySettingsW(windows::core::PCWSTR(i.szDevice.as_ptr()), ENUM_CURRENT_SETTINGS, &mut mode);
        mode.dmDisplayFrequency
    }
}

pub fn clips_folder() -> Result<PathBuf> {
    let videos = unsafe {
        let p = SHGetKnownFolderPath(&FOLDERID_Videos, KF_FLAG_DEFAULT, None)?;
        let s = p.to_string();
        CoTaskMemFree(Some(p.0 as _));
        PathBuf::from(s?)
    };
    // Versions before 1.0.0 kept clips here, and they go on being used.
    let old = videos.join("Rewind");
    let folder = if old.is_dir() { old } else { videos.join("Afterimage") };
    std::fs::create_dir_all(&folder)?;
    Ok(folder)
}

/// Opens a file or folder with the app Windows uses for it.
pub fn open(path: &Path) -> Result<()> {
    let r = unsafe { ShellExecuteW(None, w!("open"), &HSTRING::from(path), None, None, SW_SHOWNORMAL) };
    ensure!(r.0 as usize > 32, "Windows couldn't open {}", path.display());
    Ok(())
}

/// Room left on the drive a folder is on. None when Windows doesn't say.
pub fn free_space(folder: &Path) -> Option<u64> {
    let mut free = 0;
    unsafe { GetDiskFreeSpaceExW(&HSTRING::from(folder), Some(&mut free), None, None) }.ok()?;
    Some(free)
}

/// Stops Windows from deleting a file for good when it can't go to the Recycle Bin, on a network drive for one.
#[implement(IFileOperationProgressSink)]
struct OnlyRecycle;

impl IFileOperationProgressSink_Impl for OnlyRecycle_Impl {
    fn PreDeleteItem(&self, flags: u32, _: Ref<IShellItem>) -> windows::core::Result<()> {
        if flags & TSF_DELETE_RECYCLE_IF_POSSIBLE.0 as u32 == 0 { Err(E_ABORT.into()) } else { Ok(()) }
    }
    fn StartOperations(&self) -> windows::core::Result<()> {
        Ok(())
    }
    fn FinishOperations(&self, _: HRESULT) -> windows::core::Result<()> {
        Ok(())
    }
    fn PreRenameItem(&self, _: u32, _: Ref<IShellItem>, _: &PCWSTR) -> windows::core::Result<()> {
        Ok(())
    }
    fn PostRenameItem(&self, _: u32, _: Ref<IShellItem>, _: &PCWSTR, _: HRESULT, _: Ref<IShellItem>) -> windows::core::Result<()> {
        Ok(())
    }
    fn PreMoveItem(&self, _: u32, _: Ref<IShellItem>, _: Ref<IShellItem>, _: &PCWSTR) -> windows::core::Result<()> {
        Ok(())
    }
    fn PostMoveItem(
        &self,
        _: u32,
        _: Ref<IShellItem>,
        _: Ref<IShellItem>,
        _: &PCWSTR,
        _: HRESULT,
        _: Ref<IShellItem>,
    ) -> windows::core::Result<()> {
        Ok(())
    }
    fn PreCopyItem(&self, _: u32, _: Ref<IShellItem>, _: Ref<IShellItem>, _: &PCWSTR) -> windows::core::Result<()> {
        Ok(())
    }
    fn PostCopyItem(
        &self,
        _: u32,
        _: Ref<IShellItem>,
        _: Ref<IShellItem>,
        _: &PCWSTR,
        _: HRESULT,
        _: Ref<IShellItem>,
    ) -> windows::core::Result<()> {
        Ok(())
    }
    fn PostDeleteItem(&self, _: u32, _: Ref<IShellItem>, _: HRESULT, _: Ref<IShellItem>) -> windows::core::Result<()> {
        Ok(())
    }
    fn PreNewItem(&self, _: u32, _: Ref<IShellItem>, _: &PCWSTR) -> windows::core::Result<()> {
        Ok(())
    }
    fn PostNewItem(
        &self,
        _: u32,
        _: Ref<IShellItem>,
        _: &PCWSTR,
        _: &PCWSTR,
        _: u32,
        _: HRESULT,
        _: Ref<IShellItem>,
    ) -> windows::core::Result<()> {
        Ok(())
    }
    fn UpdateProgress(&self, _: u32, _: u32) -> windows::core::Result<()> {
        Ok(())
    }
    fn ResetTimer(&self) -> windows::core::Result<()> {
        Ok(())
    }
    fn PauseTimer(&self) -> windows::core::Result<()> {
        Ok(())
    }
    fn ResumeTimer(&self) -> windows::core::Result<()> {
        Ok(())
    }
}

/// Moves a file to the Recycle Bin, and fails rather than delete it for good.
pub fn recycle(path: &Path) -> Result<()> {
    let failed = || format!("{} couldn't be moved to the Recycle Bin", path.file_name().unwrap_or_default().display());
    unsafe {
        // Fails only when the thread was set up already, and then it's usable as it is.
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let work: IFileOperation = CoCreateInstance(&FileOperation, None, CLSCTX_ALL)?;
        work.SetOperationFlags(FOF_ALLOWUNDO | FOF_NO_UI | FOFX_RECYCLEONDELETE | FOFX_EARLYFAILURE)?;
        let item: IShellItem = SHCreateItemFromParsingName(&HSTRING::from(path), None).with_context(failed)?;
        let sink: IFileOperationProgressSink = OnlyRecycle.into();
        work.DeleteItem(&item, &sink)?;
        work.PerformOperations().with_context(failed)?;
    }
    ensure!(!path.exists(), failed());
    Ok(())
}

/// Where a program can be: its usual folder in Program Files, and the ones that installers noted.
fn folders(usual: &str, noted: &[(PCWSTR, PCWSTR)]) -> Vec<PathBuf> {
    let mut folders: Vec<PathBuf> = std::env::var_os("ProgramFiles").map(|p| Path::new(&p).join(usual)).into_iter().collect();
    for (key, name) in noted {
        for hive in [HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE] {
            for view in [RRF_SUBKEY_WOW6464KEY, RRF_SUBKEY_WOW6432KEY] {
                let (mut buffer, mut size) = ([0u16; 1024], 2048);
                let found = unsafe { RegGetValueW(hive, *key, *name, RRF_RT_REG_SZ | view, None, Some(buffer.as_mut_ptr() as _), Some(&mut size)) };
                if found.is_ok() {
                    folders.push(String::from_utf16_lossy(&buffer).trim_end_matches('\0').into());
                }
            }
        }
    }
    folders
}

/// Where OBS Studio can be: put there by its own installer, or by Steam.
pub fn obs_folders() -> Vec<PathBuf> {
    let steam = w!(r"Software\Microsoft\Windows\CurrentVersion\Uninstall\Steam App 1905180");
    folders("obs-studio", &[(w!(r"Software\OBS Studio"), PCWSTR::null()), (steam, w!("InstallLocation"))])
}

/// Where f0e blur is, when it's installed.
pub fn blur() -> Option<crate::blur::Tools> {
    let key = w!(r"Software\Microsoft\Windows\CurrentVersion\Uninstall\{D283CF94-CD1F-432D-B4BE-0516562C258B}_is1");
    let folders = folders("blur", &[(key, w!("InstallLocation"))]);
    let tools = |f: PathBuf| crate::blur::Tools { blur: f.join("blur-cli.exe"), ffmpeg: f.join("lib").join("ffmpeg").join("ffmpeg.exe") };
    folders.into_iter().map(tools).find(|t| t.blur.is_file() && t.ffmpeg.is_file())
}

/// Runs an installer, which can ask for permission, and waits for it. Gives the code it ended with.
pub fn run_installer(file: &Path, arguments: &str) -> Result<u32> {
    let (file, arguments) = (HSTRING::from(file), HSTRING::from(arguments));
    let mut info = SHELLEXECUTEINFOW {
        cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_NOCLOSEPROCESS,
        lpFile: PCWSTR(file.as_ptr()),
        lpParameters: PCWSTR(arguments.as_ptr()),
        nShow: SW_SHOWNORMAL.0,
        ..Default::default()
    };
    unsafe {
        ShellExecuteExW(&mut info).context("The installer didn't start")?;
        let process = windows::core::Owned::new(info.hProcess);
        WaitForSingleObject(*process, INFINITE);
        let mut code = 0;
        GetExitCodeProcess(*process, &mut code)?;
        Ok(code)
    }
}

/// A value another program keeps for this user.
pub fn kept(key: &str, name: &str) -> Option<Kept> {
    let (mut buffer, mut size, mut kind) = ([0u8; 2048], 2048, REG_VALUE_TYPE::default());
    let read = unsafe {
        RegGetValueW(HKEY_CURRENT_USER, &HSTRING::from(key), &HSTRING::from(name), RRF_RT_ANY, Some(&mut kind), Some(buffer.as_mut_ptr() as _), Some(&mut size))
    };
    let data = buffer.get(..size as usize).filter(|_| read.is_ok())?;
    match kind {
        REG_DWORD => Some(Kept::Number(u32::from_le_bytes(data.try_into().ok()?))),
        REG_BINARY => Some(Kept::Bytes(data.to_vec())),
        REG_SZ => {
            let wide: Vec<u16> = data.as_chunks::<2>().0.iter().map(|c| u16::from_le_bytes(*c)).collect();
            Some(Kept::Text(String::from_utf16_lossy(&wide).trim_end_matches('\0').into()))
        }
        _ => None,
    }
}

fn registry(key: PCWSTR, name: PCWSTR) -> String {
    let mut buffer = [0u16; 256];
    let mut size = size_of_val(&buffer) as u32;
    let _ = unsafe { RegGetValueW(HKEY_LOCAL_MACHINE, key, name, RRF_RT_REG_SZ, None, Some(buffer.as_mut_ptr() as _), Some(&mut size)) };
    String::from_utf16_lossy(&buffer).trim_end_matches('\0').into()
}

pub fn windows_version() -> String {
    let key = w!(r"SOFTWARE\Microsoft\Windows NT\CurrentVersion");
    let build = registry(key, w!("CurrentBuildNumber"));
    let name = if build.parse::<u32>().unwrap_or(0) >= 22000 { "Windows 11" } else { "Windows 10" };
    format!("{name} {} (build {build})", registry(key, w!("DisplayVersion")))
}

pub fn processor_name() -> String {
    registry(w!(r"HARDWARE\DESCRIPTION\System\CentralProcessor\0"), w!("ProcessorNameString")).trim().into()
}

pub fn memory_gb() -> f64 {
    let mut m = MEMORYSTATUSEX { dwLength: size_of::<MEMORYSTATUSEX>() as u32, ..Default::default() };
    let _ = unsafe { GlobalMemoryStatusEx(&mut m) };
    m.ullTotalPhys as f64 / (1u64 << 30) as f64
}

pub fn local_time() -> String {
    let t = unsafe { windows::Win32::System::SystemInformation::GetLocalTime() };
    format!("{}-{:02}-{:02} at {:02}.{:02}.{:02}", t.wYear, t.wMonth, t.wDay, t.wHour, t.wMinute, t.wSecond)
}

/// What was picked at the tray icon.
pub enum Tray {
    Shortcut(Shortcut),
    Folder,
    Quit,
}

const TRAY_CLICK: u32 = WM_APP + 1;
static TRAY: AtomicIsize = AtomicIsize::new(0);
static ON_TRAY: OnceLock<Box<dyn Fn(Tray) + Send + Sync>> = OnceLock::new();

/// Puts an icon next to the clock, on a thread of its own. Without one the shortcuts still work, so a failure isn't reported.
pub fn tray(on_pick: impl Fn(Tray) + Send + Sync + 'static) {
    if ON_TRAY.set(Box::new(on_pick)).is_err() {
        return;
    }
    std::thread::spawn(|| unsafe {
        let class = WNDCLASSW { lpfnWndProc: Some(tray_message), lpszClassName: w!("AfterimageTray"), ..Default::default() };
        RegisterClassW(&class);
        // Not one that only gets messages: those aren't told when the taskbar starts again.
        let Ok(window) = CreateWindowExW(WS_EX_TOOLWINDOW, class.lpszClassName, w!("Afterimage"), WS_POPUP, 0, 0, 0, 0, None, None, None, None) else { return };
        TRAY.store(window.0 as isize, Relaxed);
        show_tray(window);
        let mut m = MSG::default();
        while GetMessageW(&mut m, None, 0, 0).as_bool() {
            DispatchMessageW(&m);
        }
    });
}

fn tray_data(window: HWND) -> NOTIFYICONDATAW {
    NOTIFYICONDATAW { cbSize: size_of::<NOTIFYICONDATAW>() as u32, hWnd: window, uID: 1, ..Default::default() }
}

unsafe fn show_tray(window: HWND) {
    let mut data = tray_data(window);
    data.uFlags = NIF_ICON | NIF_MESSAGE | NIF_TIP;
    data.uCallbackMessage = TRAY_CLICK;
    data.hIcon = unsafe { app_icon(GetSystemMetrics(SM_CXSMICON)) }.unwrap_or_default();
    data.szTip.iter_mut().zip("Afterimage".encode_utf16()).for_each(|(t, c)| *t = c);
    let _ = unsafe { Shell_NotifyIconW(NIM_ADD, &data) };
}

/// Draws a bar over the tray icon for how far the first clip in the queue is, and tells more when the pointer is on it.
pub fn tray_progress(text: Option<String>, done: Option<u32>) {
    let window = TRAY.load(Relaxed);
    if window == 0 {
        return;
    }
    let mut data = tray_data(HWND(window as _));
    data.uFlags = NIF_ICON | NIF_TIP;
    let size = unsafe { GetSystemMetrics(SM_CXSMICON) };
    let Some(icon) = done.map_or_else(|| app_icon(size), |d| progress_icon(size, d)) else { return };
    data.hIcon = icon;
    let tip = text.map_or("Afterimage".into(), |t| format!("Afterimage: {t}"));
    // It has to end with a zero.
    let room = data.szTip.len() - 1;
    data.szTip[..room].iter_mut().zip(tip.encode_utf16()).for_each(|(t, c)| *t = c);
    unsafe {
        let _ = Shell_NotifyIconW(NIM_MODIFY, &data);
        let _ = DestroyIcon(icon);
    }
}

/// The app's icon with a bar along its bottom, filled from the left.
fn progress_icon(size: i32, done: u32) -> Option<HICON> {
    let base = app_icon(size)?;
    unsafe {
        let header = BITMAPINFOHEADER { biSize: size_of::<BITMAPINFOHEADER>() as u32, biWidth: size, biHeight: -size, biPlanes: 1, biBitCount: 32, ..Default::default() };
        let (dc, mut bits) = (CreateCompatibleDC(None), std::ptr::null_mut());
        let picture = CreateDIBSection(None, &BITMAPINFO { bmiHeader: header, ..Default::default() }, DIB_RGB_COLORS, &mut bits, None, 0);
        let icon = picture.ok().and_then(|picture| {
            let before = SelectObject(dc, picture.into());
            let drawn = DrawIconEx(dc, 0, 0, base, size, size, 0, None, DI_NORMAL);
            let _ = GdiFlush();
            SelectObject(dc, before);
            let pixels = std::slice::from_raw_parts_mut(bits.cast::<u32>(), (size * size) as usize);
            let filled = size as usize * done.min(100) as usize / 100;
            for row in pixels.chunks_mut(size as usize).rev().take((size as usize / 5).max(3)) {
                let (full, rest) = row.split_at_mut(filled);
                full.fill(0xFF000000 | crate::controls::accent());
                rest.fill(0xFF404040);
            }
            let mask = CreateBitmap(size, size, 1, 1, None);
            let icon = drawn.and_then(|()| CreateIconIndirect(&ICONINFO { fIcon: true.into(), hbmMask: mask, hbmColor: picture, ..Default::default() })).ok();
            let _ = (DeleteObject(mask.into()), DeleteObject(picture.into()));
            icon
        });
        let _ = (DeleteDC(dc), DestroyIcon(base));
        icon
    }
}

/// Asks first while clips are still being blurred or converted. Waits for the answer.
pub fn may_quit() -> bool {
    let count = QUEUE.list().len();
    let text = format!("{} still being blurred or converted, and the queue isn't kept. The original clips stay as they are.\n\nQuit anyway?", if count == 1 { "A clip is".into() } else { format!("{count} clips are") });
    count == 0 || unsafe { MessageBoxW(None, &HSTRING::from(text), w!("Afterimage"), MB_YESNO | MB_ICONWARNING | MB_DEFBUTTON2 | MB_SETFOREGROUND) } == IDYES
}

/// Without this the icon stays until the pointer goes over it.
pub fn remove_tray() {
    let window = TRAY.swap(0, Relaxed);
    if window != 0 {
        let _ = unsafe { Shell_NotifyIconW(NIM_DELETE, &tray_data(HWND(window as _))) };
    }
}

/// Where the pointer is when Windows doesn't show it.
pub fn hidden_pointer() -> Option<POINT> {
    let mut pointer = CURSORINFO { cbSize: size_of::<CURSORINFO>() as u32, ..Default::default() };
    unsafe { GetCursorInfo(&mut pointer) }.ok()?;
    (pointer.flags.0 & CURSOR_SHOWING.0 == 0).then_some(pointer.ptScreenPos)
}

/// Gives a window of this thread the keyboard and a visible pointer, which a full-screen game may hide and hold on to.
pub fn take_mouse(window: HWND) {
    unsafe {
        let front = GetForegroundWindow();
        if front != window {
            // Windows can refuse this from another thread than the one in front, unless they're joined. One that hangs would hang this too.
            let (ours, theirs) = (GetCurrentThreadId(), GetWindowThreadProcessId(front, None));
            let joined = theirs != 0 && theirs != ours && !IsHungAppWindow(front).as_bool() && AttachThreadInput(ours, theirs, true).as_bool();
            let _ = SetForegroundWindow(window);
            if joined {
                let _ = AttachThreadInput(ours, theirs, false);
            }
        }
        let _ = ClipCursor(None);
        let mut pointer = CURSORINFO { cbSize: size_of::<CURSORINFO>() as u32, ..Default::default() };
        if GetCursorInfo(&mut pointer).is_ok() && (pointer.flags.0 & CURSOR_SHOWING.0 == 0 || pointer.hCursor.is_invalid()) {
            // Windows counts how often it was hidden and shown. This leaves it at just shown.
            while ShowCursor(true) < 1 {}
            ShowCursor(false);
            if let Ok(arrow) = LoadCursorW(None, IDC_ARROW) {
                SetCursor(Some(arrow));
            }
        }
    }
}

/// The picture of at least this size in the app's icon file.
pub fn app_icon(size: i32) -> Option<HICON> {
    let file: &[u8] = include_bytes!("../Assets/App.ico");
    let count = u16::from_le_bytes([file[4], file[5]]) as usize;
    let width = |e: &[u8]| if e[0] == 0 { 256 } else { e[0] as i32 };
    let entries = file[6..6 + count * 16].as_chunks::<16>().0;
    let best = entries.iter().filter(|e| width(*e) >= size).min_by_key(|e| width(*e)).or(entries.iter().max_by_key(|e| width(*e)))?;
    let at = |i: usize| u32::from_le_bytes([best[i], best[i + 1], best[i + 2], best[i + 3]]) as usize;
    let picture = file.get(at(12)..at(12) + at(8))?;
    unsafe { CreateIconFromResourceEx(picture, true, 0x30000, size, size, LR_DEFAULTCOLOR) }.ok()
}

unsafe extern "system" fn tray_message(window: HWND, message: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    static STARTED: OnceLock<u32> = OnceLock::new();
    let pick = |t: Tray| {
        if let Some(f) = ON_TRAY.get() {
            f(t);
        }
    };
    unsafe {
        if message == *STARTED.get_or_init(|| RegisterWindowMessageW(w!("TaskbarCreated"))) {
            show_tray(window);
        } else if message == TRAY_CLICK && l.0 as u32 == WM_LBUTTONUP {
            pick(Tray::Shortcut(Shortcut::Overlay));
        } else if message == TRAY_CLICK && l.0 as u32 == WM_RBUTTONUP {
            let Ok(menu) = CreatePopupMenu() else { return LRESULT(0) };
            let jobs = QUEUE.list();
            for (i, job) in jobs.iter().take(10).enumerate() {
                let text = if i == 0 { format!("{} {}%: {}", job.doing, job.percent.load(Relaxed), job.name()) } else { format!("Waiting: {}", job.name()) };
                let _ = AppendMenuW(menu, MF_STRING | MF_GRAYED, 0, &HSTRING::from(text.replace('&', "&&")));
            }
            if !jobs.is_empty() {
                let _ = AppendMenuW(menu, MF_STRING, 102, w!("Stop this clip"));
                if jobs.len() > 1 {
                    let _ = AppendMenuW(menu, MF_STRING, 103, w!("Stop all"));
                }
                let _ = AppendMenuW(menu, MF_SEPARATOR, 0, None);
            }
            for (i, s) in Shortcut::ALL.iter().enumerate() {
                let _ = AppendMenuW(menu, MF_STRING, i + 1, &HSTRING::from(s.title()));
            }
            let _ = AppendMenuW(menu, MF_STRING, 100, w!("Open the clips folder"));
            let _ = AppendMenuW(menu, MF_SEPARATOR, 0, None);
            let _ = AppendMenuW(menu, MF_STRING, 101, w!("Quit Afterimage"));
            let mut at = POINT::default();
            let _ = GetCursorPos(&mut at);
            // Or the menu stays open when something else is clicked.
            let _ = SetForegroundWindow(window);
            let picked = TrackPopupMenu(menu, TPM_RETURNCMD | TPM_NONOTIFY | TPM_RIGHTBUTTON, at.x, at.y, None, window, None).0 as usize;
            let _ = DestroyMenu(menu);
            match picked {
                0 => {}
                100 => pick(Tray::Folder),
                101 => pick(Tray::Quit),
                102 => jobs.first().into_iter().for_each(|j| QUEUE.stop(j)),
                103 => QUEUE.stop_all(),
                i => pick(Tray::Shortcut(Shortcut::ALL[i - 1])),
            }
        } else {
            return DefWindowProcW(window, message, w, l);
        }
    }
    LRESULT(0)
}

type Keys = Vec<(Shortcut, Key)>;

/// Tells which shortcuts are pressed, on a thread of its own, as Windows ties them to one.
pub struct Shortcuts {
    thread: u32,
    keys: Sender<(Keys, Sender<Vec<Shortcut>>)>,
}

impl Shortcuts {
    pub fn listen(on_press: impl Fn(Shortcut) + Send + 'static) -> Result<Self> {
        let (keys, new) = channel::<(Keys, Sender<Vec<Shortcut>>)>();
        let (send, thread) = channel();
        std::thread::spawn(move || unsafe {
            let mut m = MSG::default();
            // The thread can only be sent messages once it has looked for one.
            let _ = PeekMessageW(&mut m, None, 0, 0, PM_NOREMOVE);
            let _ = send.send(GetCurrentThreadId());
            let mut mine: Keys = Vec::new();
            while GetMessageW(&mut m, None, 0, 0).as_bool() {
                if m.message == WM_HOTKEY {
                    if let Some((s, _)) = mine.iter().find(|(s, _)| *s as usize == m.wParam.0) {
                        on_press(*s);
                    }
                } else if let Ok((keys, answer)) = new.try_recv() {
                    for (s, _) in mine.drain(..) {
                        let _ = UnregisterHotKey(None, s as i32);
                    }
                    let mut taken = Vec::new();
                    for (s, key) in keys.into_iter().filter(|(_, k)| k.is_set()) {
                        match RegisterHotKey(None, s as i32, HOT_KEY_MODIFIERS(key.modifiers) | MOD_NOREPEAT, key.code) {
                            Ok(()) => mine.push((s, key)),
                            Err(_) => taken.push(s),
                        }
                    }
                    let _ = answer.send(taken);
                }
            }
        });
        Ok(Self { thread: thread.recv()?, keys })
    }

    /// Uses these from now on. Returns the ones another app already has.
    pub fn set(&self, keys: Keys) -> Result<Vec<Shortcut>> {
        let (answer, taken) = channel();
        self.keys.send((keys, answer))?;
        unsafe { PostThreadMessageW(self.thread, WM_APP, WPARAM(0), LPARAM(0))? };
        Ok(taken.recv()?)
    }
}

/// Presses a key with the ones held with it, for every program to see.
pub fn send_key(key: Key) {
    let held = [(Key::CTRL, VK_CONTROL), (Key::ALT, VK_MENU), (Key::SHIFT, VK_SHIFT), (Key::WIN, VK_LWIN)];
    let mut keys: Vec<_> = held.iter().filter(|h| key.modifiers & h.0 != 0).map(|h| h.1).collect();
    keys.push(VIRTUAL_KEY(key.code as u16));
    let input = |vk: &VIRTUAL_KEY, flags| INPUT { r#type: INPUT_KEYBOARD, Anonymous: INPUT_0 { ki: KEYBDINPUT { wVk: *vk, dwFlags: flags, ..Default::default() } } };
    let all: Vec<_> = keys.iter().map(|k| input(k, KEYBD_EVENT_FLAGS(0))).chain(keys.iter().rev().map(|k| input(k, KEYEVENTF_KEYUP))).collect();
    unsafe { SendInput(&all, size_of::<INPUT>() as i32) };
}

/// The key that's down now, with the ones held with it. None while it's only Ctrl, Alt, Shift or Win.
pub fn pressed_key() -> Option<Key> {
    let down = |code: u32| unsafe { GetKeyState(code as i32) } < 0;
    let held = [(0x12, Key::ALT), (0x11, Key::CTRL), (0x10, Key::SHIFT), (0x5B, Key::WIN), (0x5C, Key::WIN)];
    let modifiers = held.iter().filter(|h| down(h.0)).fold(0, |all, h| all | h.1);
    let code = (0x08..0xFF).find(|c| !matches!(c, 0x10..=0x12 | 0x14 | 0x5B | 0x5C | 0x90 | 0xA0..=0xA5) && down(*c))?;
    Some(Key { code, modifiers })
}

/// A signal that all copies of the program share, and whether this copy is the first.
pub fn first_copy() -> Result<(Shared<HANDLE>, bool)> {
    unsafe {
        let signal = CreateEventW(None, false, false, w!(r"Local\Afterimage"))?;
        Ok((Shared(signal), GetLastError() != ERROR_ALREADY_EXISTS))
    }
}

/// Lets the copy that's running open its overlay, in front.
pub fn wake_first_copy(signal: Shared<HANDLE>) -> Result<()> {
    unsafe {
        // Without this Windows would only let the overlay open behind other windows.
        let _ = AllowSetForegroundWindow(ASFW_ANY);
        Ok(SetEvent(*signal)?)
    }
}

/// Tells the copy that's running to finish up and end, like its own button.
pub fn ask_to_quit() -> Result<()> {
    Ok(unsafe { SetEvent(*quit_signal()?)? })
}

pub fn quit_signal() -> Result<Shared<HANDLE>> {
    Ok(Shared(unsafe { CreateEventW(None, false, false, w!(r"Local\Afterimage-quit"))? }))
}

pub fn when_woken(signal: Shared<HANDLE>, f: impl Fn() + Send + 'static) {
    std::thread::spawn(move || {
        let signal = signal;
        while unsafe { WaitForSingleObject(*signal, INFINITE) } == WAIT_OBJECT_0 {
            f();
        }
    });
}

/// Windows' interfaces used here are safe to call from any thread; the bindings can't know that.
pub struct Shared<T>(pub T);
unsafe impl<T> Send for Shared<T> {}
unsafe impl<T> Sync for Shared<T> {}

impl<T> std::ops::Deref for Shared<T> {
    type Target = T;
    fn deref(&self) -> &T {
        &self.0
    }
}

pub fn now() -> i64 {
    let mut count = 0;
    let _ = unsafe { QueryPerformanceCounter(&mut count) };
    from_counter(count)
}

/// A time of Windows' precise clock in the same units as `now`.
pub fn from_counter(count: i64) -> i64 {
    let mut per_second = 1;
    let _ = unsafe { QueryPerformanceFrequency(&mut per_second) };
    (count as i128 * crate::media::SECOND as i128 / per_second.max(1) as i128) as i64
}

/// Writes BGRA pixels, under a temporary name until the file is whole.
pub fn save_png(path: &Path, pixels: &[u8], width: u32, height: u32) -> Result<()> {
    let rgb: Vec<u8> = pixels.as_chunks::<4>().0.iter().flat_map(|p| [p[2], p[1], p[0]]).collect();
    let part = path.with_extension("part");
    image::save_buffer_with_format(&part, &rgb, width, height, image::ColorType::Rgb8, image::ImageFormat::Png)?;
    Ok(std::fs::rename(part, path)?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{sync::mpsc, time::Duration};

    #[test]
    fn the_tray_icon_shows_how_far_it_is() {
        for size in [16, 20, 32] {
            let icon = progress_icon(size, 50).unwrap();
            let pixels = unsafe {
                let mut info = ICONINFO::default();
                GetIconInfo(icon, &mut info).unwrap();
                let header = BITMAPINFOHEADER { biSize: size_of::<BITMAPINFOHEADER>() as u32, biWidth: size, biHeight: -size, biPlanes: 1, biBitCount: 32, ..Default::default() };
                let (dc, mut pixels) = (CreateCompatibleDC(None), vec![0u32; (size * size) as usize]);
                GetDIBits(dc, info.hbmColor, 0, size as u32, Some(pixels.as_mut_ptr().cast()), &mut BITMAPINFO { bmiHeader: header, ..Default::default() }, DIB_RGB_COLORS);
                let _ = (DeleteDC(dc), DeleteObject(info.hbmColor.into()), DeleteObject(info.hbmMask.into()), DestroyIcon(icon));
                pixels
            };
            let last = &pixels[(size * (size - 1)) as usize..];
            let half = size as usize / 2;
            assert!(last[..half].iter().all(|p| *p == 0xFF000000 | crate::controls::accent()) && last[half..].iter().all(|p| *p == 0xFF404040), "{last:x?}");
            // The logo is still there above it, on nothing.
            let above = &pixels[..(size * size / 2) as usize];
            assert!(above.iter().any(|p| p >> 24 == 255) && above.iter().any(|p| p >> 24 == 0));
        }
    }

    unsafe extern "system" fn hides_the_pointer(window: HWND, message: u32, w: WPARAM, l: LPARAM) -> LRESULT {
        if message == WM_SETCURSOR {
            unsafe { SetCursor(None) };
            return LRESULT(1);
        }
        unsafe { DefWindowProcW(window, message, w, l) }
    }

    unsafe extern "system" fn plain(window: HWND, message: u32, w: WPARAM, l: LPARAM) -> LRESULT {
        unsafe { DefWindowProcW(window, message, w, l) }
    }

    fn whole_screen(class: PCWSTR, on_message: WNDPROC, style: WINDOW_EX_STYLE) -> HWND {
        unsafe {
            RegisterClassW(&WNDCLASSW { lpfnWndProc: on_message, lpszClassName: class, ..Default::default() });
            let (w, h) = (GetSystemMetrics(SM_CXSCREEN), GetSystemMetrics(SM_CYSCREEN));
            CreateWindowExW(style, class, class, WS_POPUP | WS_VISIBLE, 0, 0, w, h, None, None, None, None).unwrap()
        }
    }

    fn handle_messages(for_ms: u64) {
        let (until, mut message) = (std::time::Instant::now() + Duration::from_millis(for_ms), MSG::default());
        while std::time::Instant::now() < until {
            while unsafe { PeekMessageW(&mut message, None, 0, 0, PM_REMOVE) }.as_bool() {
                unsafe { DispatchMessageW(&message) };
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    fn pointer() -> CURSORINFO {
        let mut pointer = CURSORINFO { cbSize: size_of::<CURSORINFO>() as u32, ..Default::default() };
        unsafe { GetCursorInfo(&mut pointer) }.unwrap();
        pointer
    }

    #[test]
    fn the_pointer_is_taken_from_a_full_screen_game() {
        let (ready, is_ready) = mpsc::channel();
        let game = std::thread::spawn(move || unsafe {
            let window = whole_screen(w!("AfterimageTestGame"), Some(hides_the_pointer), WINDOW_EX_STYLE(0));
            let _ = SetForegroundWindow(window);
            while ShowCursor(false) >= 0 {}
            SetCursor(None);
            let _ = ClipCursor(Some(&RECT { left: 100, top: 100, right: 200, bottom: 200 }));
            handle_messages(300);
            ready.send(()).unwrap();
            handle_messages(1500);
            let _ = DestroyWindow(window);
        });
        is_ready.recv().unwrap();
        assert!(pointer().hCursor.is_invalid() || pointer().flags.0 & CURSOR_SHOWING.0 == 0, "the game didn't hide it");
        let window = whole_screen(w!("AfterimageTestOverlay"), Some(plain), WS_EX_TOPMOST | WS_EX_TOOLWINDOW);
        for _ in 0..5 {
            take_mouse(window);
            handle_messages(100);
        }
        let (now, front, mut area) = (pointer(), unsafe { GetForegroundWindow() }, RECT::default());
        unsafe { GetClipCursor(&mut area) }.unwrap();
        // The count was left at just shown, so hiding it once hides it.
        let count = unsafe { ShowCursor(false) };
        game.join().unwrap();
        let _ = unsafe { DestroyWindow(window) };
        assert_eq!(front, window);
        assert!(now.flags.0 & CURSOR_SHOWING.0 != 0 && !now.hCursor.is_invalid(), "it's still hidden");
        assert!(area.right - area.left > 100, "it's still locked");
        assert_eq!(count, -1);
    }
}
