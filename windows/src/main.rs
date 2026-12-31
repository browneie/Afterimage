#![cfg_attr(windows, windows_subsystem = "windows")]
// The parts that don't need Windows are built and tested everywhere, where nothing calls some of them.
#![cfg_attr(not(windows), allow(dead_code))]

mod av1;
mod blur;
mod clips;
mod inputs;
mod logic;
mod media;
mod mkv;
mod mp4;
mod obs;
mod online;
mod phone;
mod qr;
mod queue;
mod recorders;
mod replay;
mod report;
mod settings;

#[cfg(windows)]
mod addons_view;
#[cfg(windows)]
mod audio;
#[cfg(windows)]
mod autotest;
#[cfg(windows)]
mod capture;
#[cfg(windows)]
mod controls;
#[cfg(windows)]
mod convert;
mod duplication;
#[cfg(windows)]
mod encoder;
#[cfg(windows)]
mod engine;
#[cfg(windows)]
mod gpu;
#[cfg(windows)]
mod overlay;
#[cfg(windows)]
mod player;
#[cfg(windows)]
mod settings_view;
#[cfg(windows)]
mod stats;
mod tool;
#[cfg(windows)]
mod system;
#[cfg(windows)]
mod ui;
#[cfg(windows)]
mod ui_test;
#[cfg(windows)]
mod update;
#[cfg(windows)]
mod welcome;

fn main() {
    #[cfg(windows)]
    {
        let all: Vec<_> = std::env::args().skip(1).collect();
        let has = |name: &str| all.iter().any(|a| a == name);
        let done = match &all[..] {
            [a] if a == "--quit" => system::ask_to_quit(),
            [a, setup, version] if a == "--update-from" => update::from_file(setup.as_ref(), version),
            _ => return ui::run(has("--autotest"), has("--quiet")),
        };
        if let Err(e) = done {
            // Seen when the output goes to a file or another program.
            eprintln!("{e:#}");
            std::process::exit(1);
        }
    }
}
