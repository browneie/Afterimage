use crate::{
    addons_view::Blur,
    blur::Preset,
    clips, convert,
    controls::{PANEL, color, line},
    engine::{Command, Engine, Event},
    overlay::{Overlay, Page, Section},
    logic::{Export, Format},
    phone, qr,
    queue::{Job, QUEUE, summary},
    report::Report,
    settings::{Key, Settings, Shortcut, duration},
    system::{self, Shortcuts},
    recorders::{self, Recorder}, online,
    welcome::{Step, Update},
};
use anyhow::{Context as _, Result, ensure};
use gpui::{
    App, AsyncApp, Bounds, Context, DisplayId, Global, PathPromptOptions, Pixels, QuitMode, Render, RenderImage, Task, Window, WindowBackgroundAppearance,
    WindowBounds, WindowHandle, WindowKind, WindowOptions, div, point, prelude::*, px, size,
};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use std::{
    collections::HashMap,
    os::windows::process::CommandExt,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU32, Ordering::Relaxed},
    },
    time::{Duration, Instant},
};
use windows::{
    Win32::{
        Foundation::{HWND, POINT, SIZE},
        Graphics::Gdi::*,
        System::Com::{COINIT_MULTITHREADED, CoInitializeEx},
        UI::{
            Shell::{IShellItemImageFactory, SHCreateItemFromParsingName, SIIGBF_THUMBNAILONLY},
            WindowsAndMessaging::*,
        },
    },
    core::{HSTRING, w},
};

pub const CHANGELOG: &str = include_str!("../../CHANGELOG.md");

/// What reaches the interface from other threads.
enum Message {
    Pressed(Shortcut),
    /// From the tray icon.
    Folder,
    /// Setup wants to replace or remove the program.
    Quit,
    /// The program was started while it's running already.
    Again,
    /// A phone had a clip saved.
    PhoneSaved,
    Engine(Event),
}

pub struct State {
    pub engine: Arc<Engine>,
    pub settings: Settings,
    file: PathBuf,
    pub folder: PathBuf,
    /// Shown in the overlay, and whether it's about something that went wrong.
    pub message: Option<(String, bool)>,
    hiding: Task<()>,
    cleaning: Task<()>,
    backing_up: Task<()>,
    pub window: Option<WindowHandle<Overlay>>,
    opening: bool,
    pub asked: Instant,
    /// The window that was in front, which gets the keyboard back when the overlay closes.
    pub before: HWND,
    notice: Option<WindowHandle<Notice>>,
    quitting: bool,
    /// What the overlay shows when it opens next, if not the clips.
    pub first_page: Option<Page>,
    /// The clips from each game that's still open.
    played: HashMap<String, Vec<PathBuf>>,
    waiting: Task<()>,
    /// The last game that closed, and what was saved in it.
    pub recap: Option<(String, Vec<PathBuf>)>,
    /// What the changelog says about the versions since the last start.
    pub news: Vec<(String, Vec<String>)>,
    shortcuts: Shortcuts,
    /// The shortcuts that another app has.
    pub taken: Vec<Shortcut>,
    send: async_channel::Sender<Message>,
    /// The test keeps the phone page to this PC, so Windows doesn't ask about the firewall.
    testing: bool,
    /// The phone page and its QR code, or why it isn't there.
    pub phone: Option<Result<(phone::Server, Arc<RenderImage>), String>>,
    pub blur: Blur,
    /// The other recorders on this PC.
    pub recorders: Vec<Recorder>,
    pub update: Update,
    /// The new version's installer, to start when this ends.
    setup: Option<PathBuf>,
}

impl Global for State {}

pub fn run(testing: bool, quiet: bool) {
    if let Err(e) = start(testing, quiet) {
        let text = HSTRING::from(format!("Afterimage couldn't start: {e:#}"));
        unsafe { MessageBoxW(None, &text, w!("Afterimage"), MB_ICONERROR) };
    }
}

fn start(testing: bool, quiet: bool) -> Result<()> {
    let (signal, first) = system::first_copy()?;
    if !first {
        ensure!(!testing, "it's open already. Quit it with the power button in its overlay, then start the test again.");
        return system::wake_first_copy(signal);
    }
    let quit_signal = system::quit_signal()?;
    let (data, folder) = if testing {
        let data = std::env::temp_dir().join(format!("Afterimage test {}", std::process::id()));
        (data.clone(), data.join("clips"))
    } else {
        let data = std::env::var_os("APPDATA").context("Windows has no folder for settings")?;
        (Path::new(&data).join("Afterimage"), system::clips_folder()?)
    };
    std::fs::create_dir_all(&data)?;
    std::fs::create_dir_all(&folder)?;
    let report = std::env::current_exe()?.with_file_name("report.txt");
    let report = if testing { Some((Report::create(&report)?, report)) } else { None };
    let file = data.join("settings.json");
    let mut settings = Settings::load(&file);
    let version = env!("CARGO_PKG_VERSION");
    // Nothing is news the first time.
    let news = if settings.seen.is_empty() || testing { Vec::new() } else { crate::logic::news(CHANGELOG, &settings.seen, version) };
    if settings.seen != version {
        settings.seen = version.into();
        settings.save(&file)?;
    }
    crate::controls::set_accent(settings.accent);
    // The test measures the interface by itself; the recorder has tests of its own.
    settings.replay_on &= !testing;
    let (send, messages) = async_channel::unbounded();
    let shortcuts = Shortcuts::listen({
        let send = send.clone();
        move |s| {
            let _ = send.try_send(Message::Pressed(s));
        }
    })?;
    gpui_platform::application().with_quit_mode(QuitMode::Explicit).run(move |cx| {
        let engine = Engine::start(settings.clone(), folder.clone(), {
            let send = send.clone();
            move |event| {
                let _ = send.try_send(Message::Engine(event));
            }
        });
        let (mine, leaving) = (send.clone(), send.clone());
        if !testing {
            system::when_woken(signal, move || {
                let _ = send.try_send(Message::Again);
            });
        }
        system::when_woken(quit_signal, move || {
            let _ = leaving.try_send(Message::Quit);
        });
        cx.set_global(State {
            engine: Arc::new(engine),
            settings,
            file,
            folder,
            message: None,
            hiding: Task::ready(()),
            cleaning: Task::ready(()),
            backing_up: Task::ready(()),
            window: None,
            opening: false,
            asked: Instant::now(),
            before: HWND::default(),
            notice: None,
            quitting: false,
            played: HashMap::new(),
            waiting: Task::ready(()),
            recap: None,
            first_page: (!news.is_empty()).then_some(Page::News),
            news: news.clone(),
            shortcuts,
            taken: Vec::new(),
            send: mine,
            testing,
            phone: None,
            blur: Blur { installed: system::blur().is_some(), installing: None, newer: None },
            recorders: recorders::find(),
            update: Update::Unknown,
            setup: None,
        });
        serve_phones(cx);
        cx.spawn(async move |cx| {
            while let Ok(message) = messages.recv().await {
                cx.update(|cx| match message {
                    Message::Pressed(s) => act(cx, s),
                    Message::Quit => quit(cx),
                    Message::Folder => {
                        if let Err(e) = system::open(&cx.global::<State>().folder) {
                            tell(cx, format!("Couldn't open the folder: {e:#}"), true);
                        }
                    }
                    Message::PhoneSaved => refresh(cx),
                    Message::Again => match cx.global::<State>().window {
                        Some(window) => {
                            let _ = window.update(cx, |_, window, _| window.activate_window());
                        }
                        None => open(cx),
                    },
                    Message::Engine(e) => happened(cx, e),
                });
            }
        })
        .detach();
        listen(cx, true);
        if let Some((report, path)) = report {
            return crate::ui_test::start(report, path, data, cx);
        }
        clean_up_later(cx);
        back_up_later(cx);
        let sending = cx.global::<State>().send.clone();
        std::thread::spawn(|| QUEUE.watch(|jobs| system::tray_progress(summary(jobs), jobs.first().map(|j| j.percent.load(Relaxed)))));
        system::tray(move |clicked| {
            // This is the icon's own thread, which can wait for an answer.
            if matches!(clicked, system::Tray::Quit) && !system::may_quit() {
                return;
            }
            let _ = sending.try_send(match clicked {
                system::Tray::Shortcut(s) => Message::Pressed(s),
                system::Tray::Folder => Message::Folder,
                system::Tray::Quit => Message::Quit,
            });
        });
        let state = cx.global_mut::<State>();
        if !state.settings.welcomed {
            state.first_page = Some(Page::Welcome(Step::list(!state.recorders.is_empty())[0]));
        }
        if !quiet || !cx.global::<State>().settings.welcomed {
            open(cx);
        }
        tell_taken(cx);
        std::thread::spawn(crate::update::clean_up);
        if cx.global::<State>().settings.check_updates {
            look_for_updates(cx, false);
        }
    });
    Ok(())
}

/// Turns the shortcuts on with the keys from the settings, or off while a new one is being chosen.
pub fn listen(cx: &mut App, on: bool) {
    let state = cx.global_mut::<State>();
    match state.shortcuts.set(if on { state.settings.keys() } else { Vec::new() }) {
        Ok(taken) => state.taken = taken,
        Err(e) => tell(cx, format!("The shortcuts stopped working: {e:#}"), true),
    }
}

fn tell_taken(cx: &mut App) {
    let state = cx.global::<State>();
    if !state.taken.is_empty() {
        let taken: Vec<_> = state.taken.iter().map(|s| state.settings.key(*s).name()).collect();
        tell(cx, format!("Another app already uses {}, so it does nothing here. You can change it in the settings.", taken.join(", ")), true);
    }
}

/// Gives a shortcut another key and starts listening for it.
pub fn set_key(cx: &mut App, shortcut: Shortcut, key: Key) {
    let mut new = cx.global::<State>().settings.clone();
    let set = new.set_key(shortcut, key);
    if set.is_ok() {
        change(cx, new);
    }
    listen(cx, true);
    match set {
        Ok(()) if cx.global::<State>().taken.contains(&shortcut) => tell_taken(cx),
        Ok(()) => {}
        Err(e) => tell(cx, e.to_string(), true),
    }
}

fn act(cx: &mut App, shortcut: Shortcut) {
    match shortcut {
        Shortcut::Overlay => toggle(cx),
        Shortcut::Settings => {
            let page = Page::Settings(Section::Video);
            if let Some(window) = cx.global::<State>().window {
                let _ = window.update(cx, |o, window, cx| o.show(page, window, cx));
            } else {
                cx.global_mut::<State>().first_page = Some(page);
                open(cx);
            }
        }
        Shortcut::Replay => {
            let on = !cx.global::<State>().engine.status().replay_on;
            replay(cx, on);
        }
        s => command(cx, s),
    }
}

/// Saves a replay, starts or stops recording, or takes a screenshot.
pub fn command(cx: &App, shortcut: Shortcut) {
    let engine = &cx.global::<State>().engine;
    match shortcut {
        Shortcut::Save => engine.send(Command::Save),
        Shortcut::Record => engine.send(Command::Record),
        Shortcut::Screenshot => engine.send(Command::Screenshot),
        Shortcut::Overlay | Shortcut::Settings | Shortcut::Replay => {}
    }
}

/// "Ctrl+Alt+S", or nothing when another app has it.
pub fn keys(cx: &App, shortcut: Shortcut) -> Option<String> {
    let state = cx.global::<State>();
    let key = state.settings.key(shortcut);
    (key.is_set() && !state.taken.contains(&shortcut)).then(|| key.name())
}

fn happened(cx: &mut App, event: Event) {
    match event {
        Event::Saved(path, seconds) => {
            remember(cx, path);
            tell(cx, format!("Replay saved, {}", duration(seconds)), false);
        }
        Event::Recorded(path, seconds) => {
            remember(cx, path);
            tell(cx, format!("Recording saved, {}", duration(seconds)), false);
        }
        Event::Session(_, seconds, marks) => {
            let marks = match marks {
                0 => String::new(),
                1 => ", with a bookmark".into(),
                n => format!(", with {n} bookmarks"),
            };
            tell(cx, format!("Session saved, {}{marks}", duration(seconds)), false);
        }
        Event::Bookmarked(seconds) => return tell(cx, format!("Bookmarked the last {}", duration(seconds)), false),
        Event::Screenshot(_) => tell(cx, "Screenshot saved".into(), false),
        Event::Error(why) => return tell(cx, why, true),
    }
    refresh(cx);
}

/// Notes which game a clip is from, to ask about when that closes.
fn remember(cx: &mut App, path: PathBuf) {
    let Some(game) = crate::clips::note(&path, crate::clips::GAME).filter(|_| cx.global::<State>().settings.recap) else { return };
    let state = cx.global_mut::<State>();
    state.played.entry(game).or_default().push(path);
    if state.played.len() == 1 {
        wait_for_games(cx);
    }
}

/// Asks what to keep from each game that closes, until none are left.
fn wait_for_games(cx: &mut App) {
    let task = cx.spawn(async |cx: &mut AsyncApp| {
        let mut missing = HashMap::<String, u32>::new();
        loop {
            cx.background_executor().timer(Duration::from_secs(3)).await;
            let open: Vec<_> = cx.background_executor().spawn(async { system::apps().into_iter().map(|a| a.name).collect() }).await;
            let going = cx.update(|cx| {
                let games: Vec<_> = cx.global::<State>().played.keys().cloned().collect();
                for game in games {
                    // Games close and open their window again when they change how they're shown.
                    let times = missing.entry(game.clone()).or_default();
                    *times = if open.contains(&game) { 0 } else { *times + 1 };
                    if *times >= 3 {
                        let saved = cx.global_mut::<State>().played.remove(&game).unwrap_or_default();
                        recap(cx, game, saved);
                    }
                }
                !cx.global::<State>().played.is_empty()
            });
            if !going {
                return;
            }
        }
    });
    cx.global_mut::<State>().waiting = task;
}

/// The next time the overlay opens it shows what was saved during a game that has closed.
pub fn recap(cx: &mut App, game: String, saved: Vec<PathBuf>) {
    // Those that were deleted, moved or renamed since are dealt with already.
    let left: Vec<_> = saved.into_iter().filter(|p| p.exists()).collect();
    if left.is_empty() || !cx.global::<State>().settings.recap {
        return;
    }
    let text = format!("You saved {} in {game}. Open the overlay to keep or delete them.", crate::logic::count(left.len(), "clip"));
    let state = cx.global_mut::<State>();
    state.recap = Some((game, left));
    state.first_page.get_or_insert(Page::Recap);
    tell(cx, text, false);
}

fn refresh(cx: &mut App) {
    if let Some(window) = cx.global::<State>().window {
        let _ = window.update(cx, |o, window, cx| o.refresh(None, window, cx));
    }
}

/// Shows a message in the overlay, or in a small window of its own while that's closed.
pub fn tell(cx: &mut App, text: String, wrong: bool) {
    let shown = cx.global::<State>().window.is_some() || cx.global::<State>().opening;
    if !shown {
        notice(cx, text.clone(), wrong);
    }
    let hiding = hide_later(cx);
    let state = cx.global_mut::<State>();
    // What went wrong is worth seeing again: a full-screen game can cover the small window.
    state.message = (shown || wrong).then_some((text, wrong));
    state.hiding = if shown { hiding } else { Task::ready(()) };
}

fn hide_later(cx: &App) -> Task<()> {
    cx.spawn(async |cx: &mut AsyncApp| {
        cx.background_executor().timer(Duration::from_secs(8)).await;
        cx.update(|cx| cx.global_mut::<State>().message = None);
    })
}

/// Saves the settings and lets the recorder know.
pub fn change(cx: &mut App, new: Settings) {
    let state = cx.global_mut::<State>();
    let clean = (new.keep_days, new.delete_for_good) != (state.settings.keep_days, state.settings.delete_for_good);
    state.engine.send(Command::Change(new.clone()));
    let saved = new.save(&state.file);
    let back_up = new.backup != state.settings.backup;
    crate::controls::set_accent(new.accent);
    state.settings = new;
    if let Err(e) = saved {
        tell(cx, format!("Couldn't save the settings: {e:#}"), true);
    }
    if clean {
        clean_up_later(cx);
    }
    if back_up {
        back_up_later(cx);
    }
    serve_phones(cx);
}

/// Brings the phone page in line with the settings and this PC's address.
pub fn serve_phones(cx: &mut App) {
    let state = cx.global_mut::<State>();
    if !state.settings.phone {
        state.phone = None;
        return;
    }
    if state.phone.as_ref().is_some_and(|p| p.as_ref().is_ok_and(|(s, _)| s.reachable())) {
        return;
    }
    // Lets go of the port before the new one takes it.
    state.phone = None;
    let mut new = None;
    if state.settings.phone_key.is_empty() {
        match phone::new_key() {
            Ok(key) => new = Some(Settings { phone_key: key, ..state.settings.clone() }),
            Err(e) => {
                state.phone = Some(Err(format!("{e:#}")));
                return;
            }
        }
    }
    // This comes back here, with a key.
    if let Some(new) = new {
        return change(cx, new);
    }
    let send = state.send.clone();
    let work = phone::Work {
        thumb: Box::new(|path| small_png(path).ok()),
        save: Box::new(|source, from, to, how, path, progress, stop| convert::export(source, from, to, how, path, progress, stop)),
        blur: Box::new({
            let file = state.file.clone();
            move || if system::blur().is_some() { Settings::load(&file).blur_presets } else { Vec::new() }
        }),
        saved: Box::new(move || {
            let _ = send.try_send(Message::PhoneSaved);
        }),
    };
    let server = phone::Server::start(&state.settings.phone_key, state.folder.clone(), !state.testing, if state.testing { 0 } else { phone::PORT }, work);
    let made = server.and_then(|s| {
        let code = qr_picture(&s.address)?;
        Ok((s, code))
    });
    state.phone = Some(made.map_err(|e| format!("{e:#}")));
}

/// Makes the old address and QR code useless.
pub fn new_phone_address(cx: &mut App) {
    cx.global_mut::<State>().phone = None;
    let new = Settings { phone_key: String::new(), ..cx.global::<State>().settings.clone() };
    change(cx, new);
}

/// Uses the shortcuts that are in the settings now.
pub fn use_keys(cx: &mut App) {
    listen(cx, true);
    tell_taken(cx);
}

/// `asked`: also says when there's nothing new or it didn't work.
pub fn look_for_updates(cx: &mut App, asked: bool) {
    if matches!(cx.global::<State>().update, Update::Asking | Update::Getting(_)) {
        return;
    }
    cx.global_mut::<State>().update = Update::Asking;
    let (send, answer) = async_channel::bounded(1);
    let own = cx.global::<State>().settings.blur_version.clone();
    let has_blur = cx.global::<State>().blur.installed && !own.is_empty();
    std::thread::spawn(move || {
        let blur = has_blur.then(|| online::newest_blur().ok()).flatten().map(|b| b.version).filter(|v| online::is_newer(v, &own));
        let _ = send.send_blocking((online::update(), blur));
    });
    cx.spawn(async move |cx| {
        let Ok((update, blur)) = answer.recv().await else { return };
        cx.update(|cx| {
            let state = cx.global_mut::<State>();
            state.blur.newer = blur;
            state.update = match update {
                Ok(Some(new)) => Update::Out(new),
                Ok(None) => Update::Newest,
                Err(e) if asked => Update::Failed(format!("{e:#}")),
                Err(_) => Update::Unknown,
            };
            let news = match (&state.update, &state.blur.newer) {
                (Update::Out(r), _) => Some(format!("Afterimage {} is out. See Settings, General", r.version)),
                (_, Some(v)) => Some(format!("f0e blur {v} is out. Update it in Settings, Add-ons")),
                _ => None,
            };
            if let Some(news) = news {
                tell(cx, news, false);
            }
            cx.refresh_windows();
        });
    })
    .detach();
    cx.refresh_windows();
}

/// Downloads the new version, then ends the program for Setup to replace it. A recording is finished first.
pub fn install_update(new: online::Release, cx: &mut App) {
    if !QUEUE.list().is_empty() {
        return tell(cx, "Clips are still being blurred or converted. Update when they're done".into(), true);
    }
    let done = Arc::new(AtomicU32::new(0));
    cx.global_mut::<State>().update = Update::Getting(done.clone());
    let (send, got) = async_channel::bounded(1);
    std::thread::spawn(move || {
        let _ = send.send_blocking(crate::update::download(&new, |p| done.store((p * 100.) as u32, Relaxed), &AtomicBool::new(false)));
    });
    cx.spawn(async move |cx| {
        let Ok(got) = got.recv().await else { return };
        cx.update(|cx| match got {
            Ok(setup) => {
                cx.global_mut::<State>().setup = Some(setup);
                quit(cx);
            }
            Err(e) => {
                cx.global_mut::<State>().update = Update::Failed(format!("{e:#}"));
                tell(cx, format!("Couldn't update: {e:#}"), true);
                cx.refresh_windows();
            }
        });
    })
    .detach();
    cx.refresh_windows();
}

pub fn open_releases(window: &mut Window, cx: &mut App) {
    // The page belongs in front now, not what was there before.
    cx.global_mut::<State>().before = HWND::default();
    close(window, cx);
    cx.open_url(online::RELEASES);
}

/// Deletes old clips a little later, so going through the choices doesn't delete by the ones on the way. Then every hour.
fn clean_up_later(cx: &mut App) {
    let cleaning = cx.spawn(async |cx: &mut AsyncApp| {
        let mut wait = Duration::from_secs(10);
        loop {
            cx.background_executor().timer(wait).await;
            wait = Duration::from_secs(3600);
            let (days, for_good, folder) = cx.update(|cx| {
                let s = cx.global::<State>();
                (s.settings.keep_days, s.settings.delete_for_good, s.folder.clone())
            });
            if days == 0 {
                return;
            }
            let (gone, kept) = cx.background_spawn(async move { clean_up(&folder, days, for_good) }).await;
            cx.update(|cx| {
                if gone > 0 {
                    let how = if for_good { "Deleted" } else { "Moved to the Recycle Bin:" };
                    tell(cx, format!("{how} {gone} old {}", if gone == 1 { "clip" } else { "clips" }), false);
                    refresh(cx);
                }
                if let Some(why) = kept {
                    tell(cx, format!("Some old clips couldn't be deleted: {why:#}"), true);
                }
            });
        }
    });
    cx.global_mut::<State>().cleaning = cleaning;
}

/// Copies favorites to the backup folder a little later. Then every hour, and sooner when it couldn't.
pub fn back_up_later(cx: &mut App) {
    let backing_up = cx.spawn(async |cx: &mut AsyncApp| {
        let (mut wait, mut told) = (Duration::from_secs(10), false);
        loop {
            cx.background_executor().timer(wait).await;
            let (to, folder) = cx.update(|cx| (cx.global::<State>().settings.backup.clone(), cx.global::<State>().folder.clone()));
            let Some(to) = to else { return };
            let work = cx.background_spawn(async move {
                let favorites: Vec<_> = crate::logic::list_clips(&folder)?.into_iter().filter(|c| c.favorite).map(|c| c.path).collect();
                crate::clips::back_up(&favorites, &folder, &to)
            });
            let done = work.await;
            wait = Duration::from_secs(if done.is_ok() { 3600 } else { 600 });
            match done {
                Ok(_) => told = false,
                // Once is enough while the drive is away.
                Err(e) if !std::mem::replace(&mut told, true) => cx.update(|cx| tell(cx, format!("Couldn't back up your favorites: {e:#}"), true)),
                Err(_) => {}
            }
        }
    });
    cx.global_mut::<State>().backing_up = backing_up;
}

/// Closes the overlay, which would cover it, and asks for a file or folder.
pub fn ask_for(folder: bool, window: &mut Window, cx: &mut App, then: impl FnOnce(PathBuf, &mut App) + 'static) {
    ask_for_files(folder, false, window, cx, |files, cx| {
        if let Some(file) = files.into_iter().next() {
            then(file, cx);
        }
    });
}

pub fn ask_for_files(folder: bool, multiple: bool, window: &mut Window, cx: &mut App, then: impl FnOnce(Vec<PathBuf>, &mut App) + 'static) {
    cx.global_mut::<State>().before = HWND::default();
    close(window, cx);
    let answer = cx.prompt_for_paths(PathPromptOptions { files: !folder, directories: folder, multiple, prompt: None });
    cx.spawn(async move |cx| {
        let Ok(answer) = answer.await else { return };
        cx.update(|cx| match answer {
            Ok(paths) => {
                if let Some(paths) = paths.filter(|p| !p.is_empty()) {
                    then(paths, cx);
                }
            }
            Err(e) => tell(cx, format!("Couldn't ask for it: {e:#}"), true),
        });
    })
    .detach();
}

static QUICK: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// Saves a part of a clip as a new file. What takes long waits for its turn, and goes on with the overlay closed.
pub fn save_part(source: PathBuf, (from, to): (f64, f64), whole: bool, how: Export, notes: Vec<(&'static str, String)>, cx: &mut App) {
    let (job, slow) = (Job::new(&source, how.doing()), how.slow());
    if slow {
        QUEUE.add(&job);
    }
    // Encoding keeps a thread busy for long, and the shared ones have thumbnails to make.
    let (send, saved) = async_channel::bounded(1);
    let work = job.clone();
    std::thread::spawn(move || {
        let save = || {
            let path = crate::logic::export_path(&work.source, &how, whole, |p| p.exists());
            let seconds = convert::export(&work.source, from, to, &how, &path, |p| work.percent.store((p * 100.) as u32, Relaxed), &work.stop)?;
            let _ = clips::set_note(&path, clips::GAME, clips::note(&work.source, clips::GAME).as_deref());
            for (key, text) in &notes {
                let _ = clips::set_note(&path, key, Some(text));
            }
            Ok((path, seconds))
        };
        let _ = send.send_blocking(if slow {
            QUEUE.run(&work, save)
        } else {
            // One after another, so two never pick the same name.
            let _turn = QUICK.lock();
            save()
        });
    });
    cx.spawn(async move |cx| {
        let saved = saved.recv().await.unwrap_or_else(|_| Err(anyhow::anyhow!("It ended unexpectedly.")));
        cx.update(|cx| {
            let mut new = None;
            match saved {
                // The list only has videos and screenshots.
                Ok((path, _)) if path.extension().is_some_and(|e| e != "mp4") => {
                    tell(cx, format!("Saved {} next to the clip", path.file_name().unwrap_or_default().to_string_lossy()), false);
                }
                Ok((path, seconds)) => {
                    tell(cx, format!("New clip saved, {}", duration(seconds)), false);
                    new = Some(path);
                }
                Err(_) if job.stop.load(Relaxed) => tell(cx, "Stopped, nothing was saved".into(), false),
                Err(e) => tell(cx, format!("Couldn't save {}: {e:#}", job.name()), true),
            }
            if let Some(window) = cx.global::<State>().window {
                let _ = window.update(cx, |o, window, cx| o.saved(&job.source, new, slow, window, cx));
            }
        });
    })
    .detach();
}

/// Queues whole clips to be blurred with a preset.
pub fn blur_clips(files: Vec<PathBuf>, preset: Preset, cx: &mut App) {
    let read = cx.background_spawn(async move {
        let one = |file: PathBuf| match crate::mp4::Clip::open(&file) {
            Ok(clip) => Ok((clip.seconds(), crate::logic::usual_sounds(clip.sounds().iter().map(|s| s.0.as_str())), file)),
            Err(e) => Err(format!("Couldn't read {}: {e:#}", file.file_name().unwrap_or_default().to_string_lossy())),
        };
        files.into_iter().map(one).collect::<Vec<_>>()
    });
    cx.spawn(async move |cx| {
        let read = read.await;
        cx.update(|cx| {
            let (mut count, mut wrong) = (0, None);
            for file in read {
                match file {
                    Ok((seconds, sounds, file)) => {
                        count += 1;
                        let how = Export { format: Format::Original, quality: 100, sounds, blur: Some(preset.clone()), keys: None };
                        save_part(file, (0., seconds), true, how, Vec::new(), cx);
                    }
                    Err(e) => wrong = Some(e),
                }
            }
            match wrong {
                Some(e) => tell(cx, e, true),
                None => tell(cx, format!("Blurring {}. The icon next to the clock shows how far it is", crate::logic::count(count, "clip")), false),
            }
        });
    })
    .detach();
}

/// Puts an MKV in the clips folder as an MP4. The MKV stays.
pub fn convert_mkv(source: PathBuf, cx: &mut App) {
    let folder = cx.global::<State>().folder.clone();
    tell(cx, "Converting…".into(), false);
    let work = cx.background_spawn(async move {
        let path = crate::mkv::output(&source, &folder);
        crate::mkv::convert(&source, &path).map(|()| path)
    });
    cx.spawn(async move |cx| {
        let done = work.await;
        cx.update(|cx| match done {
            Ok(path) => {
                tell(cx, format!("Saved {} with your clips", path.file_name().unwrap_or_default().to_string_lossy()), false);
                refresh(cx);
            }
            Err(e) => tell(cx, format!("Couldn't convert it: {e:#}"), true),
        });
    })
    .detach();
}

/// How many clips went, and why one didn't.
pub fn clean_up(folder: &Path, days: u32, for_good: bool) -> (usize, Option<anyhow::Error>) {
    let old = match clips::old(folder, days, std::time::SystemTime::now()) {
        Ok(old) => old,
        Err(e) => return (0, Some(e.into())),
    };
    let (mut gone, mut why) = (0, None);
    for path in old.into_iter().filter(|p| !QUEUE.uses(p)) {
        match if for_good { std::fs::remove_file(&path).map_err(Into::into) } else { system::recycle(&path) } {
            Ok(()) => gone += 1,
            Err(e) => why = Some(e),
        }
    }
    (gone, why)
}

pub fn replay(cx: &mut App, on: bool) {
    let new = Settings { replay_on: on, ..cx.global::<State>().settings.clone() };
    change(cx, new);
    cx.global::<State>().engine.send(Command::Replay(on));
}

fn options(cx: &App, kind: WindowKind, focus: bool, place: impl FnOnce(Bounds<Pixels>) -> Bounds<Pixels>) -> Option<WindowOptions> {
    let display = cx.find_display(DisplayId::new(system::active_monitor().0 as u64)).or_else(|| cx.primary_display())?;
    Some(WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(place(display.bounds()))),
        titlebar: None,
        focus,
        kind,
        is_movable: false,
        is_resizable: false,
        is_minimizable: false,
        display_id: Some(display.id()),
        window_background: WindowBackgroundAppearance::Transparent,
        ..Default::default()
    })
}

pub fn toggle(cx: &mut App) {
    match cx.global::<State>().window {
        Some(window) => {
            let _ = window.update(cx, |_, window, cx| close(window, cx));
        }
        None => open(cx),
    }
}

pub fn open(cx: &mut App) {
    if cx.global::<State>().opening || cx.global::<State>().window.is_some() {
        return;
    }
    // This PC may be on another network by now.
    serve_phones(cx);
    // Remembers the game in front, for clips saved while the overlay is.
    system::front_app();
    let Some(options) = options(cx, WindowKind::PopUp, true, |screen| screen) else { return };
    if let Some(notice) = cx.global_mut::<State>().notice.take() {
        let _ = notice.update(cx, |_, window, _| window.remove_window());
    }
    let hiding = hide_later(cx);
    let state = cx.global_mut::<State>();
    state.opening = true;
    state.asked = Instant::now();
    state.before = unsafe { GetForegroundWindow() };
    state.hiding = hiding;
    let window = cx.open_window(options, |window, cx| {
        hide_from_capture(window);
        window.activate_window();
        cx.new(|cx| Overlay::new(window, cx))
    });
    cx.spawn(async move |cx| {
        let window = window.await;
        cx.update(|cx| {
            cx.global_mut::<State>().opening = false;
            match window {
                Ok(w) => cx.global_mut::<State>().window = Some(w),
                Err(e) => tell(cx, format!("Couldn't open the overlay: {e:#}"), true),
            }
        });
        // A game can take a moment to let go of the mouse.
        let mut in_front = false;
        for _ in 0..15 {
            cx.background_executor().timer(Duration::from_millis(100)).await;
            let window = cx.update(|cx| cx.global::<State>().window.and_then(|w| w.update(cx, |_, window, _| hwnd(window)).ok().flatten()));
            let Some(window) = window else { return };
            let front = unsafe { GetForegroundWindow() } == window;
            // It was in front already, so the user went somewhere else.
            if in_front && !front {
                return;
            }
            in_front = front;
            system::take_mouse(window);
        }
    })
    .detach();
}

/// Closes the overlay from inside it.
pub fn close(window: &mut Window, cx: &mut App) {
    let state = cx.global_mut::<State>();
    state.window = None;
    let before = state.before;
    // Nothing is listened for while a new shortcut is being chosen.
    listen(cx, true);
    if window.is_window_active() {
        // Windows calls back into the interface for this, which can't be while it's in use here.
        cx.spawn(async move |_| {
            let _ = unsafe { SetForegroundWindow(before) };
        })
        .detach();
    }
    window.remove_window();
}

/// Closes the overlay for a folder, with `file` picked in it, or the clips folder.
pub fn open_folder(file: Option<PathBuf>, window: &mut Window, cx: &mut App) {
    let state = cx.global_mut::<State>();
    // The folder belongs in front now, not what was there before.
    state.before = HWND::default();
    let folder = state.folder.clone();
    close(window, cx);
    let opened = cx.background_spawn(async move { file.map_or_else(|| system::open(&folder), |f| show_in_folder(&f)) });
    cx.spawn(async move |cx| {
        if let Err(e) = opened.await {
            cx.update(|cx| tell(cx, format!("Couldn't open the folder: {e:#}"), true));
        }
    })
    .detach();
}

/// Ends the program once a recording that's running is safely in its file.
pub fn quit(cx: &mut App) {
    if std::mem::replace(&mut cx.global_mut::<State>().quitting, true) {
        return;
    }
    tell(cx, "Finishing up…".into(), false);
    let engine = cx.global::<State>().engine.clone();
    let done = cx.background_spawn(async move { engine.quit() });
    cx.spawn(async move |cx| {
        done.await;
        cx.update(|cx| {
            if let Some(setup) = cx.global_mut::<State>().setup.take()
                && let Err(e) = crate::update::start(&setup)
            {
                let text = HSTRING::from(format!("Couldn't update: {e:#}"));
                unsafe { MessageBoxW(None, &text, w!("Afterimage"), MB_ICONERROR) };
            }
            system::remove_tray();
            cx.quit();
        });
    })
    .detach();
}

fn hwnd(window: &Window) -> Option<HWND> {
    match HasWindowHandle::window_handle(window).ok()?.as_raw() {
        RawWindowHandle::Win32(h) => Some(HWND(h.hwnd.get() as _)),
        _ => None,
    }
}

/// A place on the screen as one in the window.
pub fn inside(mut at: POINT, window: &Window) -> Option<gpui::Point<Pixels>> {
    let scale = window.scale_factor();
    unsafe { ScreenToClient(hwnd(window)?, &mut at) }.as_bool().then(|| point(px(at.x as f32 / scale), px(at.y as f32 / scale)))
}

/// Keeps a window of ours out of recordings and screenshots. Before Windows 10 2004 it's in them.
fn hide_from_capture(window: &Window) {
    if let Some(window) = hwnd(window) {
        let _ = unsafe { SetWindowDisplayAffinity(window, WDA_EXCLUDEFROMCAPTURE) };
    }
}

pub struct Notice(String, bool);

impl Render for Notice {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let dot = div().flex_none().size(px(8.)).rounded_full().bg(color(if self.1 { 0xFFB454 } else { crate::controls::accent() }));
        let text = div().flex_1().min_w_0().line_clamp(3).child(self.0.clone());
        let look = div().size_full().flex().items_center().gap(px(12.)).px(px(18.)).rounded(px(16.)).bg(color(PANEL));
        look.border_1().border_color(line()).text_color(gpui::white()).text_size(px(14.)).font_family("Segoe UI").child(dot).child(text)
    }
}

fn notice(cx: &mut App, text: String, wrong: bool) {
    let place = |screen: Bounds<Pixels>| {
        let (w, h, gap) = (px(360.), px(if wrong { 84. } else { 56. }), px(24.));
        Bounds::new(point(screen.right() - w - gap, screen.top() + gap), size(w, h))
    };
    let Some(options) = options(cx, WindowKind::PopUp, false, place) else { return };
    let window = cx.open_window(options, move |window, cx| {
        hide_from_capture(window);
        cx.new(|_| Notice(text, wrong))
    });
    cx.spawn(async move |cx| {
        let Ok(window) = window.await else { return };
        let old = cx.update(|cx| cx.global_mut::<State>().notice.replace(window));
        if let Some(old) = old {
            let _ = old.update(cx, |_, window, _| window.remove_window());
        }
        cx.background_executor().timer(Duration::from_secs(if wrong { 8 } else { 4 })).await;
        let _ = window.update(cx, |_, window, _| window.remove_window());
        cx.update(|cx| {
            let notice = &mut cx.global_mut::<State>().notice;
            if *notice == Some(window) {
                *notice = None;
            }
        });
    })
    .detach();
}

/// Opens the folder with this file picked in it.
pub fn show_in_folder(path: &Path) -> Result<()> {
    std::process::Command::new("explorer.exe").raw_arg(format!("/select,\"{}\"", path.display())).spawn()?;
    Ok(())
}

pub fn image(pixels: Vec<u8>, width: u32, height: u32) -> Option<Arc<RenderImage>> {
    let buffer = image::RgbaImage::from_raw(width, height, pixels)?;
    Some(Arc::new(RenderImage::new(vec![image::Frame::new(buffer)])))
}

/// Black on white, with the empty border scanners need.
fn qr_picture(text: &str) -> Result<Arc<RenderImage>> {
    let code = qr::make(text)?;
    let (border, scale) = (4, 8);
    let side = (code.len() + 2 * border) * scale;
    let dark = |v: usize| (v / scale).checked_sub(border);
    let on = |x, y| dark(y).and_then(|y| code.get(y)).zip(dark(x)).and_then(|(row, x)| row.get(x)).is_some_and(|v| *v);
    let pixels = (0..side * side).flat_map(|i| if on(i % side, i / side) { [0, 0, 0, 255] } else { [255; 4] }).collect();
    image(pixels, side as u32, side as u32).context("Couldn't draw the QR code")
}

pub fn small_png(path: &Path) -> Result<Vec<u8>> {
    let p = picture(path, 480, 270)?;
    let size = p.size(0);
    let mut pixels = p.as_bytes(0).context("Windows gave an empty picture")?.to_vec();
    // From blue, green, red to what PNGs have.
    pixels.chunks_exact_mut(4).for_each(|c| c.swap(0, 2));
    let picture = image::RgbaImage::from_raw(size.width.0 as u32, size.height.0 as u32, pixels).context("Couldn't read the picture")?;
    let mut png = std::io::Cursor::new(Vec::new());
    image::DynamicImage::from(picture).to_rgb8().write_to(&mut png, image::ImageFormat::Png)?;
    Ok(png.into_inner())
}

/// The picture Windows shows for a file in a folder, no larger than this.
pub fn picture(path: &Path, width: i32, height: i32) -> Result<Arc<RenderImage>> {
    unsafe {
        // Fails only when the thread was set up already, and then it's usable as it is.
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        let item: IShellItemImageFactory = SHCreateItemFromParsingName(&HSTRING::from(path), None)?;
        let bitmap = item.GetImage(SIZE { cx: width, cy: height }, SIIGBF_THUMBNAILONLY)?;
        let read = read_bitmap(bitmap);
        let _ = DeleteObject(bitmap.into());
        read
    }
}

unsafe fn read_bitmap(bitmap: HBITMAP) -> Result<Arc<RenderImage>> {
    unsafe {
        let mut b = BITMAP::default();
        GetObjectW(bitmap.into(), size_of::<BITMAP>() as i32, Some(&raw mut b as _));
        let (w, h) = (b.bmWidth, b.bmHeight.abs());
        ensure!(w > 0 && h > 0, "Windows gave an empty picture");
        let mut info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: w,
                biHeight: -h,
                biPlanes: 1,
                biBitCount: 32,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut pixels = vec![0u8; w as usize * h as usize * 4];
        let dc = GetDC(None);
        let rows = GetDIBits(dc, bitmap, 0, h as u32, Some(pixels.as_mut_ptr() as _), &mut info, DIB_RGB_COLORS);
        ReleaseDC(None, dc);
        ensure!(rows == h, "Couldn't read the picture");
        pixels.iter_mut().skip(3).step_by(4).for_each(|a| *a = 255);
        image(pixels, w as u32, h as u32).context("Couldn't read the picture")
    }
}
