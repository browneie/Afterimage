//! Gets a game's pictures through OBS Studio's game capture hook, the way OBS's own Game Capture source does. The hook and the
//! programs that load it are the ones of the OBS that's installed. Their protocol is GPL-2.0 or later (github.com/obsproject/obs-studio).
use std::collections::HashMap;

/// Games whose anti-cheat would see a DLL inside them and may ban for it. These are never hooked.
const PROTECTED: [&str; 41] = [
    "valorant-win64-shipping.exe", "valorant.exe", "league of legends.exe", "leagueoflegends.exe", "robloxplayerbeta.exe", "windows10universal.exe",
    "cs2.exe", "csgo.exe", "dota2.exe", "deadlock.exe", "fortniteclient-win64-shipping.exe", "r5apex.exe", "r5apex_dx12.exe", "tslgame.exe",
    "rainbowsix.exe", "rainbowsix_be.exe", "destiny2.exe", "escapefromtarkov.exe", "dayz_x64.exe", "gta5.exe", "gta5_enhanced.exe", "cod.exe",
    "modernwarfare.exe", "blackops6.exe", "overwatch.exe", "marvel-win64-shipping.exe", "rocketleague.exe", "deadbydaylight-win64-shipping.exe",
    "eldenring.exe", "nightreign.exe", "thefinals.exe", "naraka.exe", "pubg.exe", "robloxplayer.exe", "robloxplayerlauncher.exe",
    "fortniteclient-win64-shipping_eac.exe", "fortniteclient-win64-shipping_be.exe", "fortniteclient-win64-shipping_eac_eos.exe", "rustclient.exe",
    "arma3_x64.exe", "vrchat.exe",
];

/// What anti-cheat installs beside a game, or a few folders above it.
const MARKERS: [&str; 14] = [
    "EasyAntiCheat", "EasyAntiCheat_EOS", "EasyAntiCheat_x64.dll", "EasyAntiCheat_EOS_Setup.exe", "BattlEye", "BEClient_x64.dll", "BEService_x64.exe",
    "nProtect", "GameGuard", "XIGNCODE", "mhyprot2.sys", "ACE-Base.sys", "PnkBstrA.exe", "vgk.sys",
];

/// Why a game isn't hooked, or None when it may be.
pub fn blocked(program: &std::path::Path) -> Option<String> {
    let title = program.file_stem()?.to_string_lossy().into_owned();
    let name = program.file_name()?.to_string_lossy().to_lowercase();
    let near = || program.ancestors().skip(1).take(4).filter(|f| f.parent().is_some()).any(|f| MARKERS.iter().any(|m| f.join(m).exists()));
    (PROTECTED.contains(&name.as_str()) || near()).then(|| format!("{title} has anti-cheat that could ban you for it"))
}

/// The hook's folder inside OBS's, which newer versions moved. Written with Windows' own slashes, which loading it into a game needs.
fn hook_folder(obs: &std::path::Path) -> Option<std::path::PathBuf> {
    let files = ["graphics-hook64.dll", "inject-helper64.exe", "get-graphics-offsets64.exe"];
    ["core/win-capture/data", "data/obs-plugins/win-capture"].iter().map(|f| obs.join(f).components().collect::<std::path::PathBuf>()).find(|f| files.iter().all(|n| f.join(n).is_file()))
}

/// What the hook wants to know about Windows' graphics, in its order, from what OBS's helper prints.
fn offsets(printed: &str) -> [u32; 19] {
    let mut known = HashMap::new();
    let mut section = "";
    for line in printed.lines().map(str::trim) {
        if let Some(name) = line.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
            section = name;
        } else if let Some((name, value)) = line.split_once('=') {
            let value = value.trim();
            let number = value.strip_prefix("0x").map_or_else(|| value.parse().ok(), |hex| u32::from_str_radix(hex, 16).ok());
            number.map(|n| known.insert(format!("{section}.{}", name.trim()), n));
        }
    }
    [
        "d3d8.present", "d3d9.present", "d3d9.present_ex", "d3d9.present_swap", "d3d9.d3d9_clsoff", "d3d9.is_d3d9ex_clsoff", "dxgi.present", "dxgi.resize",
        "dxgi.present1", "ddraw.surface_create", "ddraw.surface_restore", "ddraw.surface_release", "ddraw.surface_unlock", "ddraw.surface_blt",
        "ddraw.surface_flip", "ddraw.surface_set_palette", "ddraw.palette_set_entries", "dxgi.release", "d3d12.execute_command_lists",
    ]
    .map(|name| known.get(name).copied().unwrap_or(0))
}

#[cfg(windows)]
pub use hook::{Frames, Hook, folder};

#[cfg(windows)]
mod hook {
    use super::*;
    use crate::{gpu::Gpu, system};
    use anyhow::{Context, Result, bail, ensure};
    use std::{
        os::windows::process::CommandExt,
        path::{Path, PathBuf},
        process::{Command, Stdio},
        sync::Arc,
        time::{Duration, Instant},
    };
    use windows::{
        Win32::{
            Foundation::{HANDLE, HWND, WAIT_OBJECT_0},
            Graphics::{
                Direct3D::{D3D11_PRIMITIVE_TOPOLOGY_TRIANGLESTRIP, Fxc::D3DCompile},
                Direct3D11::*,
                Dxgi::Common::*,
            },
            System::{Memory::*, Threading::*},
            UI::WindowsAndMessaging::GetWindowThreadProcessId,
        },
        core::{HSTRING, Owned, PCSTR, s},
    };

    // hook_info in OBS's graphics-hook-info.h, which is 648 bytes long.
    const TYPE: usize = 8;
    const WINDOW: usize = 12;
    const MAP: usize = 40;
    const FLIP: usize = 48;
    const INTERVAL: usize = 56;
    const FORCE_MEMORY: usize = 65;
    const OVERLAYS: usize = 66;
    const PLAIN_SRGB: usize = 67;
    const OFFSETS: usize = 68;
    const SIZE: usize = 648;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;

    /// A piece of memory that's shared with the game.
    struct Shared {
        view: MEMORY_MAPPED_VIEW_ADDRESS,
        _map: Owned<HANDLE>,
    }

    impl Shared {
        fn open(name: &str, size: usize, access: FILE_MAP) -> windows::core::Result<Self> {
            unsafe {
                let map = Owned::new(OpenFileMappingW(access.0, false, &HSTRING::from(name))?);
                let view = MapViewOfFile(*map, access, 0, 0, size);
                if view.Value.is_null() { Err(windows::core::Error::from_thread()) } else { Ok(Self { view, _map: map }) }
            }
        }

        /// `at` has to be within the size it was opened with.
        fn read<T: Copy>(&self, at: usize) -> T {
            unsafe { ((self.view.Value as *const u8).add(at) as *const T).read_unaligned() }
        }

        fn write<T: Copy>(&self, at: usize, value: T) {
            unsafe { ((self.view.Value as *mut u8).add(at) as *mut T).write_unaligned(value) }
        }
    }

    impl Drop for Shared {
        fn drop(&mut self) {
            let _ = unsafe { UnmapViewOfFile(self.view) };
        }
    }

    /// OBS's hook in a game. It stays there but stops copying when this goes.
    pub struct Hook {
        pub id: u32,
        info: Shared,
        ready: Owned<HANDLE>,
        exit: Owned<HANDLE>,
        stop: Owned<HANDLE>,
        /// The hook stops when this isn't there any more.
        _alive: Owned<HANDLE>,
    }

    // Handles and shared memory can be used from any thread.
    unsafe impl Send for Hook {}
    unsafe impl Sync for Hook {}

    impl Drop for Hook {
        fn drop(&mut self) {
            let _ = unsafe { SetEvent(*self.stop) };
        }
    }

    fn event(name: &str, id: u32) -> Option<Owned<HANDLE>> {
        let name = HSTRING::from(format!("CaptureHook_{name}{id}"));
        unsafe { OpenEventW(SYNCHRONIZATION_ACCESS_RIGHTS(SYNCHRONIZATION_SYNCHRONIZE.0 | EVENT_MODIFY_STATE.0), false, &name).ok().map(|h| Owned::new(h)) }
    }

    fn signaled(event: HANDLE, wait: u32) -> bool {
        unsafe { WaitForSingleObject(event, wait) == WAIT_OBJECT_0 }
    }

    /// Where OBS keeps the hook, when it's installed.
    pub fn folder() -> Option<PathBuf> {
        system::obs_folders().iter().find_map(|f| super::hook_folder(f))
    }

    impl Hook {
        /// Loads the hook into a game and waits for its first picture, which takes a few seconds.
        pub fn start(id: u32, window: isize, fps: u32) -> Result<Self> {
            let program = system::program(id).context("It can't be opened. It may run as administrator")?;
            if let Some(why) = blocked(&program) {
                bail!(why);
            }
            let folder = folder().context("OBS Studio isn't installed. Get it from obsproject.com")?;
            let bits = if system::is_32_bit(id)? { "32" } else { "64" };
            let helper = |name: &str| {
                let mut c = Command::new(folder.join(format!("{name}{bits}.exe")));
                c.current_dir(&folder).creation_flags(CREATE_NO_WINDOW).stdin(Stdio::null());
                c
            };
            let alive = unsafe { Owned::new(CreateMutexW(None, false, &HSTRING::from(format!("CaptureHook_KeepAlive{id}")))?) };
            let printed = helper("get-graphics-offsets").output().context("OBS's helper didn't start")?;
            let offsets = offsets(&String::from_utf8_lossy(&printed.stdout));
            // One that's in the game already is told to start over.
            match event("Restart", id) {
                Some(restart) => unsafe { SetEvent(*restart)? },
                None => load(helper("inject-helper"), &folder.join(format!("graphics-hook{bits}.dll")), id, window)?,
            }
            let started = Instant::now();
            let (info, init, ready, exit, stop) = loop {
                let info = Shared::open(&format!("CaptureHook_HookInfo{id}"), SIZE, FILE_MAP_READ | FILE_MAP_WRITE).ok();
                if let (Some(info), Some(init), Some(ready), Some(exit), Some(stop)) =
                    (info, event("Initialize", id), event("HookReady", id), event("Exit", id), event("Stop", id))
                {
                    break (info, init, ready, exit, stop);
                }
                ensure!(started.elapsed() < Duration::from_secs(8), "OBS's hook didn't start in it");
                std::thread::sleep(Duration::from_millis(50));
            };
            let hook = Self { id, info, ready, exit, stop, _alive: alive };
            hook.pace(fps);
            hook.info.write(FORCE_MEMORY, 0u8);
            hook.info.write(OVERLAYS, 0u8);
            hook.info.write(PLAIN_SRGB, 1u8);
            offsets.iter().enumerate().for_each(|(i, o)| hook.info.write(OFFSETS + i * 4, *o));
            unsafe { SetEvent(*init)? };
            let started = Instant::now();
            while !signaled(*hook.ready, 100) {
                ensure!(!hook.gone(), "It closed");
                ensure!(started.elapsed() < Duration::from_secs(10), "OBS's hook didn't send a picture");
            }
            Ok(hook)
        }

        /// Copying more pictures than are recorded would only slow the game down.
        fn pace(&self, fps: u32) {
            self.info.write(INTERVAL, 1_000_000_000 / u64::from(fps.max(1)));
        }

        pub fn gone(&self) -> bool {
            signaled(*self.exit, 0) || !system::is_running(self.id)
        }
    }

    /// First straight into the game, then OBS's other way, through its window.
    fn load(helper: Command, hook: &Path, id: u32, window: isize) -> Result<()> {
        let program = helper.get_program().to_owned();
        let run = |how: &str, id: u32| -> Result<i32> {
            let mut c = Command::new(&program);
            c.current_dir(hook.parent().unwrap_or(Path::new("."))).creation_flags(CREATE_NO_WINDOW).stdin(Stdio::null());
            let mut child = c.arg(hook).args([how, &id.to_string()]).spawn().context("OBS's helper didn't start. An antivirus may have stopped it")?;
            let started = Instant::now();
            loop {
                if let Some(code) = child.try_wait()? {
                    return Ok(code.code().unwrap_or(-1));
                }
                if started.elapsed() > Duration::from_secs(20) {
                    let _ = child.kill();
                    let _ = child.wait();
                    bail!("OBS's helper didn't finish");
                }
                std::thread::sleep(Duration::from_millis(20));
            }
        };
        let straight = run("0", id)?;
        if straight == 0 {
            return Ok(());
        }
        let thread = unsafe { GetWindowThreadProcessId(HWND(window as _), None) };
        ensure!(thread != 0, "OBS's hook couldn't be loaded ({straight})");
        let through = run("1", thread)?;
        ensure!(through == 0, "OBS's hook couldn't be loaded ({straight}, {through})");
        Ok(())
    }

    /// A hooked game's pictures, on one graphics device.
    pub struct Frames {
        hook: Arc<Hook>,
        gpu: Gpu,
        shared: ID3D11Texture2D,
        /// What's recorded from, as the game can draw over the shared one at any time.
        own: ID3D11Texture2D,
        turn: Option<Turn>,
        pub size: (u32, u32),
    }

    // The device is protected for use from more than one thread, and this is only on one at a time.
    unsafe impl Send for Frames {}

    /// The formats the converter takes. Others, like HDR ones, are left to the usual capture.
    fn plain(f: DXGI_FORMAT) -> Option<DXGI_FORMAT> {
        match f {
            DXGI_FORMAT_B8G8R8A8_UNORM | DXGI_FORMAT_B8G8R8A8_UNORM_SRGB | DXGI_FORMAT_B8G8R8A8_TYPELESS => Some(DXGI_FORMAT_B8G8R8A8_UNORM),
            DXGI_FORMAT_R8G8B8A8_UNORM | DXGI_FORMAT_R8G8B8A8_UNORM_SRGB | DXGI_FORMAT_R8G8B8A8_TYPELESS => Some(DXGI_FORMAT_R8G8B8A8_UNORM),
            _ => None,
        }
    }

    impl Frames {
        pub fn open(gpu: &Gpu, hook: Arc<Hook>, fps: u32) -> Result<Self> {
            hook.pace(fps);
            ensure!(hook.info.read::<u32>(TYPE) == 1, "OBS's hook can only copy it through memory, which isn't supported");
            let name = format!("CaptureHook_Texture_{}_{}", hook.info.read::<u32>(WINDOW), hook.info.read::<u32>(MAP));
            let handle: u32 = Shared::open(&name, 4, FILE_MAP_READ).context("The picture OBS's hook shares isn't there")?.read(0);
            let mut shared: Option<ID3D11Texture2D> = None;
            unsafe { gpu.device.OpenSharedResource(HANDLE(handle as usize as _), &mut shared) }.context("Its pictures can't be opened. It may run on another graphics card")?;
            let shared = shared.context("Windows gave no picture")?;
            let mut d = D3D11_TEXTURE2D_DESC::default();
            unsafe { shared.GetDesc(&mut d) };
            let format = plain(d.Format).with_context(|| format!("It draws in a format that can't be recorded this way ({}, maybe HDR)", d.Format.0))?;
            let own = gpu.texture(d.Width, d.Height, format, false)?;
            // OpenGL games have the bottom row first.
            let turn = if hook.info.read::<u8>(FLIP) != 0 { Some(Turn::new(gpu, d.Width, d.Height, format)?) } else { None };
            Ok(Self { hook, gpu: gpu.clone(), shared, own, turn, size: (d.Width, d.Height) })
        }

        /// The game's picture as it is now.
        pub fn next(&mut self, fps: u32) -> Result<&ID3D11Texture2D> {
            ensure!(!self.hook.gone(), "The game was closed.");
            // It starts over when the game's size changes.
            if signaled(*self.hook.ready, 0) {
                *self = Self::open(&self.gpu, self.hook.clone(), fps)?;
            }
            match &self.turn {
                Some(t) => t.draw(&self.gpu, &self.shared, &self.own)?,
                None => unsafe { self.gpu.context.CopyResource(&self.own, &self.shared) },
            }
            Ok(&self.own)
        }
    }

    /// Turns a picture the right way up.
    struct Turn {
        copy: ID3D11Texture2D,
        vertex: ID3D11VertexShader,
        pixel: ID3D11PixelShader,
        raster: ID3D11RasterizerState,
    }

    const SHADER: &str = "
        Texture2D tex : register(t0);
        float4 vs(uint id : SV_VertexID) : SV_Position { return float4((id & 1) * 2.0 - 1, 1 - (id >> 1) * 2.0, 0, 1); }
        float4 ps(float4 pos : SV_Position) : SV_Target
        {
            uint w, h;
            tex.GetDimensions(w, h);
            return float4(tex.Load(int3(pos.x, h - 1 - uint(pos.y), 0)).rgb, 1);
        }";

    fn compile(entry: PCSTR, target: PCSTR) -> Result<Vec<u8>> {
        unsafe {
            let mut code = None;
            D3DCompile(SHADER.as_ptr() as _, SHADER.len(), None, None, None, entry, target, 0, 0, &mut code, None).context("A shader can't be made")?;
            let code = code.context("Windows gave no shader")?;
            Ok(std::slice::from_raw_parts(code.GetBufferPointer() as *const u8, code.GetBufferSize()).to_vec())
        }
    }

    impl Turn {
        fn new(gpu: &Gpu, width: u32, height: u32, format: DXGI_FORMAT) -> Result<Self> {
            let (mut vertex, mut pixel, mut raster) = (None, None, None);
            unsafe {
                gpu.device.CreateVertexShader(&compile(s!("vs"), s!("vs_4_0"))?, None, Some(&mut vertex))?;
                gpu.device.CreatePixelShader(&compile(s!("ps"), s!("ps_4_0"))?, None, Some(&mut pixel))?;
                let desc = D3D11_RASTERIZER_DESC { FillMode: D3D11_FILL_SOLID, CullMode: D3D11_CULL_NONE, ..Default::default() };
                gpu.device.CreateRasterizerState(&desc, Some(&mut raster))?;
            }
            Ok(Self { copy: gpu.texture(width, height, format, false)?, vertex: vertex.unwrap(), pixel: pixel.unwrap(), raster: raster.unwrap() })
        }

        fn draw(&self, gpu: &Gpu, from: &ID3D11Texture2D, to: &ID3D11Texture2D) -> Result<()> {
            let (mut view, mut target, mut d) = (None, None, D3D11_TEXTURE2D_DESC::default());
            unsafe {
                gpu.device.CreateShaderResourceView(&self.copy, None, Some(&mut view))?;
                gpu.device.CreateRenderTargetView(to, None, Some(&mut target))?;
                to.GetDesc(&mut d);
                let c = &gpu.context;
                // The encoder uses the same device, and mustn't get in between.
                let lock: ID3D11Multithread = windows::core::Interface::cast(c)?;
                lock.Enter();
                c.CopyResource(&self.copy, from);
                c.OMSetRenderTargets(Some(&[target]), None);
                c.RSSetViewports(Some(&[D3D11_VIEWPORT { Width: d.Width as f32, Height: d.Height as f32, MaxDepth: 1.0, ..Default::default() }]));
                c.RSSetState(&self.raster);
                c.IASetInputLayout(None);
                c.IASetPrimitiveTopology(D3D11_PRIMITIVE_TOPOLOGY_TRIANGLESTRIP);
                c.VSSetShader(&self.vertex, None);
                c.PSSetShader(&self.pixel, None);
                c.PSSetShaderResources(0, Some(&[view]));
                c.Draw(4, 0);
                c.PSSetShaderResources(0, Some(&[None]));
                c.OMSetRenderTargets(None, None);
                lock.Leave();
            }
            Ok(())
        }
    }

    /// Turns a picture with a white top half upside down, for the test.
    pub fn try_turning() -> Result<()> {
        let gpu = Gpu::new()?;
        let (from, to) = (gpu.texture(64, 64, DXGI_FORMAT_B8G8R8A8_UNORM, false)?, gpu.texture(64, 64, DXGI_FORMAT_B8G8R8A8_UNORM, false)?);
        let picture: Vec<u8> = (0..64 * 64).flat_map(|i| if i < 64 * 32 { [255u8; 4] } else { [0, 0, 0, 255] }).collect();
        unsafe { gpu.context.UpdateSubresource(&from, 0, None, picture.as_ptr() as _, 64 * 4, 0) };
        Turn::new(&gpu, 64, 64, DXGI_FORMAT_B8G8R8A8_UNORM)?.draw(&gpu, &from, &to)?;
        let turned = gpu.read(&to, 0, &gpu.texture(64, 64, DXGI_FORMAT_B8G8R8A8_UNORM, true)?)?;
        ensure!(turned[0] == 0 && turned[64 * 63 * 4] == 255, "a picture wasn't turned the right way up");
        Ok(())
    }
}

#[cfg(windows)]
pub use hook::try_turning;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn offsets_are_read() {
        let o = offsets("[d3d9]\r\npresent=0x84c0\r\n[dxgi]\r\npresent=0x10\r\nresize = 32\r\nbad=x\r\n");
        assert_eq!((o[1], o[6], o[7], o[8]), (0x84c0, 16, 32, 0));
    }

    #[test]
    fn the_hook_is_found_in_old_and_new_obs() {
        let root = std::env::temp_dir().join(format!("afterimage-hook-{}", std::process::id()));
        for (obs, inside) in [("new", "core/win-capture/data"), ("old", "data/obs-plugins/win-capture")] {
            let folder = root.join(obs).join(inside);
            std::fs::create_dir_all(&folder).unwrap();
            std::fs::write(folder.join("graphics-hook64.dll"), "").unwrap();
            std::fs::write(folder.join("inject-helper64.exe"), "").unwrap();
            assert_eq!(hook_folder(&root.join(obs)), None);
            std::fs::write(folder.join("get-graphics-offsets64.exe"), "").unwrap();
            assert_eq!(hook_folder(&root.join(obs)), Some(folder));
        }
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn anti_cheat_is_seen() {
        let root = std::env::temp_dir().join(format!("anti-cheat-{}", std::process::id()));
        let game = root.join("a").join("b").join("Game.exe");
        std::fs::create_dir_all(game.parent().unwrap()).unwrap();
        assert_eq!(blocked(&game), None);
        assert!(blocked(&root.join("CS2.exe")).is_some());
        std::fs::create_dir(root.join("EasyAntiCheat")).unwrap();
        assert!(blocked(&game).is_some());
        std::fs::remove_dir_all(&root).unwrap();
    }
}
