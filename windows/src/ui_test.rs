use crate::{
    addons_view::Typing,
    welcome::Step,
    autotest,
    clips,
    logic::{Choice, Filter, frame_at, list_clips, spread},
    overlay::{Overlay, Page, Section},
    report::Report,
    settings::{Key, Settings, Shortcut},
    settings_view::Toggle,
    stats::Meter,
    system,
    ui::{self, State},
};
use anyhow::{Context as _, Result, bail, ensure};
use gpui::{AnyWindowHandle, App, AsyncApp, Context, FutureExt, KeyDownEvent, KeyUpEvent, Keystroke, PlatformInput, Window, WindowHandle, prelude::*, px};
use std::{
    cell::RefCell,
    path::{Path, PathBuf},
    rc::Rc,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

/// Beyond this many seconds the interface itself is stuck, and no time limit inside it can run.
const STUCK: u64 = 180;

/// Runs every test, writes the report and ends the program.
pub fn start(report: Report, path: PathBuf, data: PathBuf, cx: &mut App) {
    ui::tell(cx, "Afterimage is testing itself. Please leave the PC alone until the report opens.".into(), false);
    cx.spawn(async move |cx| {
        let recorder = report.clone();
        let sample = cx.background_spawn(async move { autotest::run(&recorder) }).await;
        let test = Test { alive: watch(&report, &path), report: report.clone() };
        test.run(sample.as_deref(), cx).await;
        *test.alive.lock().unwrap() = None;
        let engine = cx.update(|cx| cx.global::<State>().engine.clone());
        let done = report.clone();
        cx.background_spawn(async move {
            engine.quit();
            autotest::clean_up(&done);
            if let Err(e) = std::fs::remove_dir_all(&data) {
                done.fail("Interface: removing the test's files", &e.to_string());
            }
        })
        .await;
        report.finish();
        let _ = ui::show_in_folder(&path);
        cx.update(|cx| cx.quit());
    })
    .detach();
}

type Alive = Arc<Mutex<Option<(Instant, String)>>>;

/// Ends the program with a report when the interface hangs so hard that nothing on it runs any more.
fn watch(report: &Report, path: &Path) -> Alive {
    let alive: Alive = Arc::new(Mutex::new(Some((Instant::now(), "Interface".into()))));
    let (seen, report, path) = (alive.clone(), report.clone(), path.to_path_buf());
    std::thread::spawn(move || {
        loop {
            let Some((since, name)) = seen.lock().unwrap().clone() else { return };
            if since.elapsed() > Duration::from_secs(STUCK) {
                report.fail(&name, "the interface hung, so the tests after this one didn't run");
                report.finish();
                let _ = ui::show_in_folder(&path);
                std::process::exit(1);
            }
            std::thread::sleep(Duration::from_secs(1));
        }
    });
    alive
}

struct Test {
    report: Report,
    alive: Alive,
}

type Handle = WindowHandle<Overlay>;

async fn pause(cx: &AsyncApp, ms: u64) {
    cx.background_executor().timer(Duration::from_millis(ms)).await;
}

fn with<R>(window: Handle, cx: &mut AsyncApp, f: impl FnOnce(&mut Overlay, &mut Window, &mut Context<Overlay>) -> R) -> Result<R> {
    window.update(cx, f).context("the overlay isn't open")
}

/// Waits until the overlay is in some state. Whoever calls this has a time limit.
async fn until(window: Handle, cx: &mut AsyncApp, ready: impl Fn(&Overlay) -> bool) -> Result<()> {
    while !with(window, cx, |o, _, _| ready(o))? {
        pause(cx, 15).await;
    }
    Ok(())
}

/// Presses and lets go of a key, the way it arrives from Windows.
async fn press(window: Handle, cx: &mut AsyncApp, key: &'static str) -> Result<()> {
    let keystroke = Keystroke::parse(key)?.with_simulated_ime();
    let window = AnyWindowHandle::from(window);
    let down = KeyDownEvent { keystroke: keystroke.clone(), is_held: false, prefer_character_input: false };
    window.update(cx, |_, window, cx| window.dispatch_event(PlatformInput::KeyDown(down), cx)).context("the overlay isn't open")?;
    // A window that this key closed has no use for the rest.
    let _ = window.update(cx, |_, window, cx| window.dispatch_event(PlatformInput::KeyUp(KeyUpEvent { keystroke }), cx));
    pause(cx, 60).await;
    Ok(())
}

async fn open(cx: &mut AsyncApp) -> Result<Handle> {
    cx.update(ui::open);
    loop {
        if let Some(window) = cx.update(|cx| cx.global::<State>().window) {
            until(window, cx, |o| o.timing.first_drawn.get().is_some()).await?;
            return Ok(window);
        }
        pause(cx, 5).await;
    }
}

async fn close(cx: &mut AsyncApp) {
    cx.update(|cx| {
        if cx.global::<State>().window.is_some() {
            ui::toggle(cx);
        }
    });
    pause(cx, 150).await;
}

fn settings(cx: &AsyncApp) -> Settings {
    cx.update(|cx| cx.global::<State>().settings.clone())
}

fn times(ms: Vec<f64>) -> String {
    let n = ms.len();
    spread(ms).map_or("none".into(), |(average, most, worst)| format!("average {average:.2} ms, 99% under {most:.2} ms, worst {worst:.2} ms ({n})"))
}

impl Test {
    fn doing(&self, name: &str) {
        *self.alive.lock().unwrap() = Some((Instant::now(), name.into()));
        self.report.doing(name);
    }

    /// One test with a time limit. A failure is written down and the next one still runs.
    async fn step(&self, name: &str, seconds: u64, cx: &AsyncApp, test: impl Future<Output = Result<String>>) -> bool {
        self.doing(name);
        let result = match test.with_timeout(Duration::from_secs(seconds), cx.background_executor()).await {
            Ok(result) => result,
            Err(_) => Err(anyhow::anyhow!("not done after {seconds} seconds")),
        };
        match &result {
            Ok(detail) => self.report.pass(name, detail),
            Err(e) => self.report.fail(name, &format!("{e:#}")),
        }
        result.is_ok()
    }

    /// What this program uses over some seconds. Gives its private RAM.
    async fn usage(&self, name: &str, cx: &AsyncApp) -> Option<f64> {
        self.doing(name);
        let mut meter = match Meter::new(std::process::id()) {
            Ok(m) => m,
            Err(e) => {
                self.report.skip(name, &format!("Windows gave no numbers: {e}"));
                return None;
            }
        };
        for _ in 0..5 {
            pause(cx, 1000).await;
            meter.sample();
        }
        let usage = meter.usage();
        self.report.note(name, &usage.to_string());
        Some(usage.private_mb)
    }

    async fn run(&self, sample: Option<&Path>, cx: &mut AsyncApp) {
        let folder = cx.update(|cx| cx.global::<State>().folder.clone());
        self.step("Interface: shortcuts", 5, cx, shortcuts(cx.clone())).await;
        self.step("Interface: changing a shortcut and pressing it", 20, cx, change_shortcut(cx.clone())).await;
        close(cx).await;
        let closed = self.usage("Interface: overlay closed", cx).await;

        self.step("Interface: a screenshot shows up in the clips", 30, cx, screenshot(cx.clone())).await;
        close(cx).await;
        self.step("Interface: Esc closes one thing at a time", 40, cx, escape(cx.clone())).await;
        close(cx).await;
        self.step("Interface: drop-downs by keyboard", 90, cx, keyboard(cx.clone())).await;
        close(cx).await;
        self.step("Interface: every setting can be changed and is saved", 60, cx, every_setting(cx.clone(), folder.with_file_name("settings.json"))).await;
        close(cx).await;
        self.step("Interface: overlay layouts", 30, cx, layouts(cx.clone())).await;
        close(cx).await;
        self.step("Interface: keeping or deleting a game's clips", 30, cx, after_a_game(cx.clone())).await;
        close(cx).await;
        self.step("Interface: blur presets and typing", 40, cx, presets(cx.clone())).await;
        close(cx).await;
        self.step("Interface: welcome screen and settings from other recorders", 40, cx, welcome(self.report.clone(), cx.clone())).await;
        close(cx).await;
        self.step("Interface: turning the phone page on and off", 30, cx, phone_access(cx.clone())).await;
        close(cx).await;

        match sample {
            Some(sample) => self.clips(sample, &folder, cx).await,
            None => self.report.skip("Interface: playing and trimming", "the recorder's tests left no clip to play"),
        }
        close(cx).await;

        self.step("Interface: opens and closes 20 times", 120, cx, open_often(self.report.clone(), cx.clone())).await;
        close(cx).await;
        pause(cx, 2000).await;
        if let (Some(before), Some(after)) = (closed, self.usage("Interface: overlay closed again, after 20 times", cx).await) {
            // The first opening loads fonts and the graphics driver, which stay.
            self.report.note("Interface: RAM kept after everything", &format!("{:+.0} MB", after - before));
        }
    }

    async fn clips(&self, sample: &Path, folder: &Path, cx: &mut AsyncApp) {
        let (from, copies) = (sample.to_path_buf(), folder.to_path_buf());
        // Links instead of copies: 25 clips that take the room of one.
        let made = cx.background_spawn(async move { (0..25).try_for_each(|i| std::fs::hard_link(&from, copies.join(format!("Replay {i:02}.mp4")))) });
        if let Err(e) = made.await {
            return self.report.skip("Interface: playing and trimming", &format!("couldn't set up the clips: {e}"));
        }
        let window = Rc::new(RefCell::new(None));
        let loaded = self.step("Interface: clip list, thumbnails and first picture", 60, cx, load(self.report.clone(), window.clone(), cx.clone())).await;
        let Some(window) = window.take().filter(|_| loaded) else {
            return self.report.skip("Interface: playing and trimming", "no clip could be opened");
        };
        self.step("Interface: nothing is drawn while nothing changes", 30, cx, still(self.report.clone(), window, cx.clone())).await;
        self.usage("Interface: overlay open, still", cx).await;
        self.step("Interface: seeking and stepping", 40, cx, seek(self.report.clone(), window, cx.clone())).await;
        self.step("Interface: playing and pausing", 40, cx, play(self.report.clone(), window, cx.clone())).await;
        let _ = with(window, cx, |o, window, cx| {
            o.seek(0., window, cx);
            o.toggle_play(window, cx);
        });
        self.usage("Interface: overlay open, playing", cx).await;
        let _ = with(window, cx, |o, _, _| o.pause());
        self.step("Interface: scrolling the clips", 20, cx, scroll(self.report.clone(), window, cx.clone())).await;
        self.step("Interface: trimming", 60, cx, trim(window, cx.clone())).await;
        self.step("Interface: favorites, games and old clips", 40, cx, sorting(window, cx.clone())).await;
        self.step("Interface: deleting to the Recycle Bin", 30, cx, delete(window, cx.clone())).await;
    }
}

async fn shortcuts(cx: AsyncApp) -> Result<String> {
    let (taken, set) = cx.update(|cx| (cx.global::<State>().taken.clone(), cx.global::<State>().settings.clone()));
    let list = |of: &dyn Fn(&Shortcut) -> bool| Shortcut::ALL.iter().filter(|s| of(s)).map(|s| set.key(*s).name()).collect::<Vec<_>>().join(", ");
    let others = list(&|s| taken.contains(s));
    // Other apps may have some, and the overlay says which. All of them means that something of ours is still running.
    ensure!(taken.len() < Shortcut::ALL.len(), "taken by another app: {others}");
    let others = if taken.is_empty() { String::new() } else { format!(", another app has {others}") };
    Ok(format!("{} registered{others}", list(&|s| !taken.contains(s))))
}

/// Chooses another key for the overlay in the settings, then really presses it.
async fn change_shortcut(mut cx: AsyncApp) -> Result<String> {
    let window = open(&mut cx).await?;
    let old = settings(&cx).key(Shortcut::Overlay);
    let new = Key { code: 0x7A, modifiers: Key::CTRL | Key::ALT | Key::SHIFT };
    with(window, &mut cx, |o, window, cx| {
        o.show(Page::Settings(Section::Shortcuts), window, cx);
        o.choose(Some(Shortcut::Overlay), cx);
        o.chose(settings_key(cx, Shortcut::Save), cx);
    })?;
    ensure!(settings(&cx).key(Shortcut::Overlay) == old, "a key that's used for something else was accepted");
    with(window, &mut cx, |o, _, cx| {
        o.choose(Some(Shortcut::Overlay), cx);
        o.chose(new, cx);
    })?;
    ensure!(settings(&cx).key(Shortcut::Overlay) == new, "the new key wasn't kept");
    ensure!(!cx.update(|cx| cx.global::<State>().taken.contains(&Shortcut::Overlay)), "another app has {}", new.name());
    close(&mut cx).await;
    let pressed = Instant::now();
    system::send_key(new);
    while cx.update(|cx| cx.global::<State>().window.is_none()) {
        ensure!(pressed.elapsed() < Duration::from_secs(5), "pressing {} didn't open the overlay", new.name());
        pause(&cx, 5).await;
    }
    let took = pressed.elapsed().as_secs_f64() * 1000.;
    cx.update(|cx| ui::set_key(cx, Shortcut::Overlay, old));
    ensure!(settings(&cx).key(Shortcut::Overlay) == old, "the old key didn't come back");
    Ok(format!("{} opened the overlay after {took:.0} ms", new.name()))
}

fn settings_key(cx: &gpui::App, shortcut: Shortcut) -> Key {
    cx.global::<State>().settings.key(shortcut)
}

async fn screenshot(mut cx: AsyncApp) -> Result<String> {
    let window = open(&mut cx).await?;
    until(window, &mut cx, |o| o.timing.list.is_some()).await?;
    let before = with(window, &mut cx, |o, _, _| o.clips.len())?;
    cx.update(|cx| ui::command(cx, Shortcut::Screenshot));
    until(window, &mut cx, |o| o.clips.len() > before).await?;
    picture(window, &mut cx).await?;
    Ok(String::new())
}

async fn escape(mut cx: AsyncApp) -> Result<String> {
    let window = open(&mut cx).await?;
    with(window, &mut cx, |o, window, cx| {
        o.show(Page::Settings(Section::Replay), window, cx);
        o.open_list(Choice::Length, cx);
    })?;
    pause(&cx, 100).await;
    press(window, &mut cx, "escape").await?;
    let now = with(window, &mut cx, |o, _, _| (o.list.is_none(), o.page))?;
    ensure!(now == (true, Page::Settings(Section::Replay)), "Esc in an open list didn't close only the list");
    press(window, &mut cx, "escape").await?;
    ensure!(with(window, &mut cx, |o, _, _| o.page)? == Page::Clips, "Esc in the settings didn't go back to the clips");
    press(window, &mut cx, "escape").await?;
    ensure!(cx.update(|cx| cx.global::<State>().window.is_none()), "Esc didn't close the overlay");
    Ok(String::new())
}

/// Replay length is the one choice too long for segments, and the last thing on its page.
async fn keyboard(mut cx: AsyncApp) -> Result<String> {
    let window = open(&mut cx).await?;
    let choice = Choice::Length;
    with(window, &mut cx, |o, window, cx| o.show(Page::Settings(Section::Replay), window, cx))?;
    pause(&cx, 100).await;
    let focused = |cx: &mut AsyncApp| with(window, cx, |_, window, cx| window.focused(cx));
    press(window, &mut cx, "tab").await?;
    let first = focused(&mut cx)?;
    let mut stops = 0;
    loop {
        press(window, &mut cx, "tab").await?;
        stops += 1;
        if focused(&mut cx)? == first {
            break;
        }
        ensure!(stops < 60, "Tab never got around the page");
    }
    ensure!(stops > 1, "Tab doesn't move");
    for _ in 1..stops {
        press(window, &mut cx, "tab").await?;
    }
    press(window, &mut cx, "enter").await?;
    ensure!(with(window, &mut cx, |o, _, _| o.list.map(|l| l.0))? == Some(choice), "Enter didn't open the list");
    for i in 0..choice.labels().len() {
        press(window, &mut cx, "home").await?;
        for _ in 0..i {
            press(window, &mut cx, "down").await?;
        }
        ensure!(with(window, &mut cx, |o, _, _| o.list)? == Some((choice, i)), "the arrow keys didn't get to row {}", i + 1);
        press(window, &mut cx, "enter").await?;
        ensure!(with(window, &mut cx, |o, _, _| o.list.is_none())?, "Enter didn't close the list");
        ensure!(choice.picked(&settings(&cx)) == Some(i), "Enter didn't pick row {}", i + 1);
        press(window, &mut cx, "space").await?;
        ensure!(with(window, &mut cx, |o, _, _| o.list)? == Some((choice, i)), "Space didn't open the list at the picked row");
    }
    let before = choice.picked(&settings(&cx));
    press(window, &mut cx, "up").await?;
    press(window, &mut cx, "escape").await?;
    ensure!(choice.picked(&settings(&cx)) == before, "Esc changed the setting");
    Ok(format!("{}, {} rows, {stops} places for Tab", choice.title(), choice.labels().len()))
}

async fn every_setting(mut cx: AsyncApp, file: PathBuf) -> Result<String> {
    let window = open(&mut cx).await?;
    for section in Section::ALL {
        with(window, &mut cx, |o, window, cx| o.show(Page::Settings(section), window, cx))?;
        pause(&cx, 150).await;
    }
    let saved = |cx: &AsyncApp, what: &str| {
        let now = settings(cx);
        ensure!(Settings::load(&file) == now, "{what} wasn't saved");
        Ok(now)
    };
    let mut changes = 0;
    for choice in Choice::ALL {
        let usual = choice.picked(&Settings::default()).context("a default isn't offered")?;
        for i in (0..choice.labels().len()).chain([usual]) {
            with(window, &mut cx, |o, _, cx| o.pick(choice, i, cx))?;
            ensure!(choice.picked(&saved(&cx, choice.title())?) == Some(i), "{} didn't change", choice.title());
            changes += 1;
        }
    }
    for toggle in Toggle::ALL {
        let before = toggle.on(&settings(&cx));
        for on in [!before, before] {
            with(window, &mut cx, |o, _, cx| o.flip(toggle, cx))?;
            ensure!(toggle.on(&saved(&cx, "a switch")?) == on, "{toggle:?} didn't change");
            // The Instant Replay switch follows the recorder, which needs a moment to start and stop.
            until(window, &mut cx, |o| toggle != Toggle::Replay || o.status.replay_on == on).await?;
            changes += 1;
        }
    }
    Ok(format!("{changes} changes read back from the file"))
}

/// Closes a pretend game and deletes one of the two clips from it, which are copies made here.
async fn after_a_game(mut cx: AsyncApp) -> Result<String> {
    let (before, folder) = cx.update(|cx| (cx.global::<State>().settings.clone(), cx.global::<State>().folder.clone()));
    ensure!(folder.starts_with(std::env::temp_dir()), "the clips aren't the test's own");
    let source = std::fs::read_dir(&folder)?.flatten().map(|f| f.path()).find(|p| p.extension().is_some_and(|e| e == "mp4")).context("there's no clip")?;
    let copies = ["Game one.mp4", "Game two.mp4"].map(|n| folder.join(n));
    for c in &copies {
        std::fs::copy(&source, c)?;
    }
    cx.update(|cx| {
        ui::change(cx, Settings { recap: true, ..before.clone() });
        ui::recap(cx, "Test game".into(), copies.to_vec());
    });
    let window = open(&mut cx).await?;
    until(window, &mut cx, |o| o.page == Page::Recap && copies.iter().all(|c| o.clips.iter().any(|i| i.path == *c))).await.context("the overlay didn't ask")?;
    with(window, &mut cx, |o, _, cx| {
        o.unwanted.insert(copies[0].clone());
        cx.notify();
    })?;
    pause(&cx, 300).await;
    with(window, &mut cx, |o, window, cx| o.finish_recap(window, cx))?;
    until(window, &mut cx, |o| !o.clips.iter().any(|i| i.path == copies[0])).await.context("the clip that wasn't wanted is still there")?;
    ensure!(!copies[0].exists() && copies[1].exists(), "the wrong clip was deleted");
    std::fs::remove_file(&copies[1])?;
    cx.update(|cx| ui::change(cx, before));
    Ok("one of two deleted".into())
}

/// Draws the clips page in every layout, with and without the clips.
async fn layouts(mut cx: AsyncApp) -> Result<String> {
    ensure!([16, 24, 32, 300].iter().all(|s| crate::system::app_icon(*s).is_some()), "the tray icon can't be read");
    let window = open(&mut cx).await?;
    let usual = Choice::Layout.picked(&Settings::default()).context("the usual layout isn't offered")?;
    let mut tried = async || -> Result<()> {
        for i in 0..Choice::Layout.labels().len() {
            with(window, &mut cx, |o, _, cx| o.pick(Choice::Layout, i, cx))?;
            for _ in 0..2 {
                with(window, &mut cx, |o, _, cx| o.show_gallery(cx))?;
                pause(&cx, 200).await;
            }
        }
        with(window, &mut cx, |o, window, cx| o.show(Page::News, window, cx))?;
        pause(&cx, 200).await;
        with(window, &mut cx, |o, window, cx| o.show(Page::Clips, window, cx))
    };
    let done = tried().await;
    with(window, &mut cx, |o, _, cx| o.pick(Choice::Layout, usual, cx))?;
    done.map(|()| "all five and the news drawn".into())
}

/// Makes a preset by keyboard, changes, renames and deletes it.
async fn presets(mut cx: AsyncApp) -> Result<String> {
    let window = open(&mut cx).await?;
    let had = settings(&cx).blur_presets;
    let installed = cx.update(|cx| std::mem::replace(&mut cx.global_mut::<State>().blur.installed, true));
    let tried = async {
        with(window, &mut cx, |o, window, cx| {
            o.show(Page::Settings(Section::Addons), window, cx);
            o.start_typing(Typing::New, window, cx);
        })?;
        for key in ["m", "y", "space", "x", "backspace", "1", "enter"] {
            press(window, &mut cx, key).await?;
        }
        let name = |cx: &AsyncApp| settings(cx).blur_presets.last().map(|p| p.name.clone()).unwrap_or_default();
        ensure!(settings(&cx).blur_presets.len() == had.len() + 1, "typing a name and Enter made no preset");
        ensure!(name(&cx) == "my 1", "the new preset is called \"{}\" instead of \"my 1\"", name(&cx));
        let amount = |cx: &AsyncApp| settings(cx).blur_presets.last().map(|p| p.get("blur amount").to_string()).unwrap_or_default();
        let before = amount(&cx);
        with(window, &mut cx, |o, _, cx| o.press_blur("blur amount", false, cx))?;
        ensure!(amount(&cx) != before, "the minus button changes nothing");
        with(window, &mut cx, |o, window, cx| {
            o.press_blur("advanced", true, cx);
            o.press_blur("timescale", true, cx);
            o.press_blur("filters", true, cx);
            o.start_typing(Typing::Value("blur amount"), window, cx);
            o.typing = Some((Typing::Value("blur amount"), "abc".into()));
        })?;
        // Every setting is on screen now.
        pause(&cx, 300).await;
        press(window, &mut cx, "enter").await?;
        ensure!(with(window, &mut cx, |o, _, _| o.typing.is_some())?, "a value that makes no sense was taken");
        with(window, &mut cx, |o, _, cx| {
            o.typing = Some((Typing::Value("blur amount"), "1.35".into()));
            o.finish_typing(cx);
        })?;
        ensure!(amount(&cx) == "1.35", "a typed value wasn't kept: {}", amount(&cx));
        with(window, &mut cx, |o, window, cx| o.start_typing(Typing::Rename, window, cx))?;
        press(window, &mut cx, "2").await?;
        press(window, &mut cx, "enter").await?;
        ensure!(name(&cx) == "my 12", "renaming gave \"{}\"", name(&cx));
        with(window, &mut cx, |o, window, cx| o.start_typing(Typing::Rename, window, cx))?;
        press(window, &mut cx, "escape").await?;
        ensure!(with(window, &mut cx, |o, _, _| (o.typing.is_none(), o.page))? == (true, Page::Settings(Section::Addons)), "Esc didn't only stop typing");
        with(window, &mut cx, |o, _, cx| o.delete_preset(cx))?;
        ensure!(settings(&cx).blur_presets == had, "deleting left something else behind");
        Ok("made, changed, renamed and deleted".into())
    }
    .await;
    cx.update(|cx| {
        cx.global_mut::<State>().blur.installed = installed;
        ui::change(cx, Settings { blur_presets: had, ..cx.global::<State>().settings.clone() });
    });
    tried
}

async fn welcome(report: Report, mut cx: AsyncApp) -> Result<String> {
    let found = cx.update(|cx| cx.global::<State>().recorders.clone());
    for r in &found {
        report.note("Other recorder", &format!("{}: {}", r.name, r.apply(&mut settings(&cx)).join(", ")));
    }
    let window = open(&mut cx).await?;
    for step in Step::ALL {
        with(window, &mut cx, |o, window, cx| o.show(Page::Welcome(step), window, cx))?;
        pause(&cx, 150).await;
    }
    cx.update(|cx| ui::change(cx, Settings { welcomed: false, ..cx.global::<State>().settings.clone() }));
    press(window, &mut cx, "escape").await?;
    ensure!(with(window, &mut cx, |o, _, _| o.page)? == Page::Clips && settings(&cx).welcomed, "Esc didn't leave the welcome screen for good");
    Ok(format!("{} steps, {} other recorders found", Step::ALL.len(), found.len()))
}

async fn phone_access(mut cx: AsyncApp) -> Result<String> {
    let window = open(&mut cx).await?;
    let address = |cx: &AsyncApp| -> Result<String> {
        cx.update(|cx| match &cx.global::<State>().phone {
            Some(Ok((server, _))) => Ok(server.address.clone()),
            Some(Err(e)) => bail!("the phone page didn't start: {e}"),
            None => bail!("the phone page isn't on"),
        })
    };
    let answers = async |cx: &AsyncApp, address: String| cx.background_spawn(async move { crate::phone::fetch(&address, "GET", "clips", "").map(|a| a.0) }).await;
    with(window, &mut cx, |o, window, cx| {
        o.show(Page::Settings(Section::Phone), window, cx);
        o.flip(Toggle::Phone, cx);
    })?;
    pause(&cx, 300).await;
    let first = address(&cx)?;
    ensure!(answers(&cx, first.clone()).await? == 200, "the phone page doesn't answer");
    cx.update(crate::ui::new_phone_address);
    let second = address(&cx)?;
    ensure!(second != first && answers(&cx, second.clone()).await? == 200, "a new address doesn't work");
    let old = second.rsplit_once(':').zip(first.trim_end_matches('/').rsplit_once('/')).map(|(a, b)| format!("{}:{}/{}/", a.0, a.1.split('/').next().unwrap_or_default(), b.1));
    ensure!(answers(&cx, old.context("odd address")?).await? == 404, "the old address still works");
    with(window, &mut cx, |o, _, cx| o.flip(Toggle::Phone, cx))?;
    ensure!(address(&cx).is_err() && answers(&cx, second).await.is_err(), "it still answers after it was turned off");
    Ok("answers, changes its address, and stops".into())
}

async fn load(report: Report, opened: Rc<RefCell<Option<Handle>>>, mut cx: AsyncApp) -> Result<String> {
    let window = open(&mut cx).await?;
    *opened.borrow_mut() = Some(window);
    until(window, &mut cx, |o| o.timing.list.is_some() && o.timing.thumbs.len() >= o.clips.len()).await?;
    // The newest may be the screenshot.
    let found = with(window, &mut cx, |o, window, cx| {
        let clip = o.clips.iter().find(|c| c.video).cloned();
        o.timing.first_picture = None;
        clip.map(|c| o.open_clip(c, false, window, cx))
    })?;
    ensure!(found.is_some(), "the list has no clips");
    picture(window, &mut cx).await?;
    let (clips, thumbs, list, each, first) =
        with(window, &mut cx, |o, _, _| (o.clips.len(), o.thumbs.len(), o.timing.list, o.timing.thumbs.clone(), o.timing.first_picture))?;
    report.note("Interface: reading the clip list", &format!("{:.2} ms for {clips} files", list.unwrap_or_default()));
    report.note("Interface: each thumbnail", &times(each));
    report.note("Interface: first picture of a clip", &format!("{:.0} ms after opening it", first.unwrap_or_default()));
    ensure!(thumbs == clips, "Windows made {thumbs} thumbnails for {clips} files");
    Ok(format!("{clips} files"))
}

/// Waits for the picture to be up to date.
async fn picture(window: Handle, cx: &mut AsyncApp) -> Result<()> {
    until(window, cx, |o| o.current.as_ref().is_some_and(|c| c.error.is_some() || (c.picture.is_some() && c.waiting.is_none() && c.wanted.is_none()))).await?;
    match with(window, cx, |o, _, _| o.current.as_ref().and_then(|c| c.error.clone()))? {
        Some(e) => bail!(e),
        None => Ok(()),
    }
}

/// What was drawn while `f` ran: when each drawing began and the milliseconds it took.
async fn drawn(window: Handle, cx: &mut AsyncApp, f: impl AsyncFnOnce(&mut AsyncApp) -> Result<()>) -> Result<Vec<(Instant, f64)>> {
    let frames = Rc::new(RefCell::new(Vec::new()));
    with(window, cx, |o, _, _| o.timing.frames = Some(frames.clone()))?;
    let done = f(cx).await;
    with(window, cx, |o, _, _| o.timing.frames = None)?;
    done?;
    Ok(frames.take())
}

fn note_drawing(report: &Report, when: &str, frames: &[(Instant, f64)]) {
    report.note(&format!("Interface: time to draw, {when}"), &times(frames.iter().map(|f| f.1).collect()));
    let between = frames.windows(2).map(|w| (w[1].0 - w[0].0).as_secs_f64() * 1000.).collect();
    report.note(&format!("Interface: time between drawings, {when}"), &times(between));
}

async fn still(report: Report, window: Handle, mut cx: AsyncApp) -> Result<String> {
    picture(window, &mut cx).await?;
    pause(&cx, 9000).await; // messages are gone by then
    let frames = drawn(window, &mut cx, async |cx| {
        pause(cx, 4000).await;
        Ok(())
    })
    .await?;
    note_drawing(&report, "still", &frames);
    ensure!(frames.len() <= 4, "drawn {} times in 4 seconds", frames.len());
    Ok(format!("drawn {} times in 4 seconds", frames.len()))
}

fn position(window: Handle, cx: &mut AsyncApp) -> Result<f64> {
    with(window, cx, |o, _, _| o.current.as_ref().map(|c| c.position))?.context("no clip is open")
}

async fn seek(report: Report, window: Handle, mut cx: AsyncApp) -> Result<String> {
    let clip = with(window, &mut cx, |o, _, _| o.details())?.context("the clip can't be read")?;
    let frame = 1. / clip.fps as f64;
    let mut took = Vec::new();
    for part in [0.5, 0.1, 0.9, 0.3] {
        let to = clip.seconds * part;
        let started = Instant::now();
        with(window, &mut cx, |o, window, cx| o.seek(to, window, cx))?;
        picture(window, &mut cx).await?;
        took.push(started.elapsed().as_secs_f64() * 1000.);
        let at = position(window, &mut cx)?;
        ensure!((at - to).abs() < 2. * frame, "asked for {to:.3} s and got {at:.3} s");
    }
    let at = |cx: &mut AsyncApp| {
        with(window, cx, |o, _, _| {
            let c = o.current.as_ref()?;
            let p = c.player.as_ref()?;
            Some((frame_at(c.position, &c.times), p.shown, c.position, p.position(), p.picture_time()))
        })?
        .context("the clip closed")
    };
    let mut before = at(&mut cx)?;
    let mut steps = Vec::new();
    // Enough of them to meet both short and long frames.
    for key in ["right", "right", "right", "right", "right", "left", "left"] {
        let started = Instant::now();
        press(window, &mut cx, key).await?;
        picture(window, &mut cx).await?;
        steps.push(started.elapsed().as_secs_f64() * 1000.);
        let now = at(&mut cx)?;
        let expected = if key == "right" { before.0 + 1 } else { before.0 - 1 };
        ensure!(
            now.0 == expected && now.1 > before.1,
            "{key} (frame, pictures shown, our time, player's time, picture's time): {before:?} became {now:?} after {:.0} ms",
            steps[steps.len() - 1]
        );
        before = now;
    }
    report.note("Interface: one frame on or back", &times(steps));
    let detours = with(window, &mut cx, |o, _, _| o.timing.detours)?;
    report.note("Interface: steps that Windows ignored and needed the long way", &format!("{detours} of 7"));
    Ok(format!("until the picture is there: {}", times(took)))
}

async fn play(report: Report, window: Handle, mut cx: AsyncApp) -> Result<String> {
    with(window, &mut cx, |o, window, cx| {
        window.focus(&o.focus, cx);
        o.seek(0., window, cx);
    })?;
    picture(window, &mut cx).await?;
    let now = |cx: &mut AsyncApp| {
        with(window, cx, |o, _, _| {
            let c = o.current.as_ref()?;
            Some((c.playing, c.position, c.player.as_ref()?.shown))
        })?
        .context("the clip closed")
    };
    press(window, &mut cx, "space").await?;
    pause(&cx, 700).await; // getting going isn't part of the numbers
    let start = now(&mut cx)?;
    ensure!(start.0, "Space didn't start the clip");
    let frames = drawn(window, &mut cx, async |cx| {
        pause(cx, 4000).await;
        Ok(())
    })
    .await?;
    let end = now(&mut cx)?;
    press(window, &mut cx, "space").await?;
    let stopped = now(&mut cx)?;
    pause(&cx, 500).await;
    let later = now(&mut cx)?;
    let fps = with(window, &mut cx, |o, _, _| o.details())?.context("the clip can't be read")?.fps;
    let (went, got) = (end.1 - start.1, end.2 - start.2);
    let shown = format!("{got} of {:.0} pictures shown in {went:.1} s of a {fps} fps clip", went * fps as f64);
    note_drawing(&report, "playing", &frames);
    ensure!((3.0..5.0).contains(&went), "4 seconds of playing moved the clip by {went:.1} s ({shown})");
    ensure!(!stopped.0 && !later.0 && (later.1 - stopped.1).abs() < 0.1, "Space didn't pause the clip ({shown})");
    Ok(shown)
}

async fn scroll(report: Report, window: Handle, mut cx: AsyncApp) -> Result<String> {
    let far = with(window, &mut cx, |o, _, _| o.row.max_offset().x)?.abs();
    ensure!(far > px(1.), "there's nothing to scroll");
    let frames = drawn(window, &mut cx, async |cx| {
        for i in 0..120 {
            let (send, drawn) = async_channel::bounded(1);
            with(window, cx, |o, window, cx| {
                o.row.set_offset(gpui::point(-far * (i as f32 / 119.), px(0.)));
                cx.notify();
                cx.on_next_frame(window, move |_, _, _| {
                    let _ = send.try_send(());
                });
            })?;
            let _ = drawn.recv().await;
        }
        Ok(())
    })
    .await?;
    note_drawing(&report, "scrolling", &frames);
    let at = with(window, &mut cx, |o, _, _| o.row.offset().x)?;
    ensure!((at + far).abs() < px(2.), "the row didn't get to its end");
    Ok(format!("{} drawings", frames.len()))
}

async fn trim(window: Handle, mut cx: AsyncApp) -> Result<String> {
    let folder = cx.update(|cx| cx.global::<State>().folder.clone());
    let before = list_clips(&folder)?;
    let (source, length) =
        with(window, &mut cx, |o, _, _| o.current.as_ref().map(|c| (c.item.clone(), o.length())))?.context("no clip is open")?;
    let choose = |cx: &mut AsyncApp| {
        with(window, cx, |o, window, cx| {
            o.begin_trim(window, cx);
            o.move_trim(true, length * 0.2, window, cx);
            o.move_trim(false, length * 0.6, window, cx);
        })
    };
    choose(&mut cx)?;
    press(window, &mut cx, "escape").await?;
    ensure!(with(window, &mut cx, |o, _, _| o.trim.is_none())?, "Esc didn't cancel trimming");
    choose(&mut cx)?;
    press(window, &mut cx, "enter").await?;
    until(window, &mut cx, |o| o.saving == 0 && o.clips.len() > before.len()).await?;
    let now = list_clips(&folder)?;
    let new = now.iter().find(|c| !before.iter().any(|b| b.path == c.path)).context("trimming saved no file")?;
    ensure!(new.name == format!("{} (trimmed)", source.name), "the trimmed clip has another name than expected");
    ensure!(std::fs::metadata(&source.path)?.len() == source.bytes, "the original changed");
    let seconds = crate::mp4::Clip::open(&new.path)?.seconds();
    // It starts at the keyframe before the handle, so it can be longer but not shorter.
    ensure!(seconds > length * 0.4 - 0.1 && seconds < length * 0.6 + 0.1, "kept {seconds:.1} s of {length:.1} s");
    until(window, &mut cx, |o| o.current.as_ref().is_some_and(|c| c.item.path == new.path)).await?;
    picture(window, &mut cx).await?;
    Ok(format!("{seconds:.1} s of {length:.1} s kept, and it opens"))
}

async fn sorting(window: Handle, mut cx: AsyncApp) -> Result<String> {
    let folder = cx.update(|cx| cx.global::<State>().folder.clone());
    let game = clips::make_folder(&folder, Some("Test game"))?;
    let sample = list_clips(&folder)?.into_iter().find(|c| c.video).context("there's no clip")?.path;
    let paths = [game.join("Replay 2020-01-02 at 03.04.05.mp4"), game.join("Replay 2020-01-02 at 03.04.06.mp4")];
    for path in &paths {
        std::fs::copy(&sample, path)?;
        clips::set_note(path, clips::GAME, Some("Test game"))?;
    }
    with(window, &mut cx, |o, window, cx| o.show_only(Filter::All, window, cx))?;
    until(window, &mut cx, |o| paths.iter().all(|p| o.clips.iter().any(|c| c.path == *p))).await?;
    with(window, &mut cx, |o, window, cx| o.show_only(Filter::Game("Test game".into()), window, cx))?;
    until(window, &mut cx, |o| o.shown().count() == 2 && o.current.as_ref().is_some_and(|c| paths.contains(&c.item.path))).await?;
    picture(window, &mut cx).await?;
    let kept = with(window, &mut cx, |o, window, cx| {
        o.favorite(window, cx);
        o.current.as_ref().map(|c| c.item.path.clone())
    })?;
    let kept = kept.context("no clip is open")?;
    with(window, &mut cx, |o, window, cx| o.show_only(Filter::Favorites, window, cx))?;
    until(window, &mut cx, |o| o.shown().count() == 1 && o.shown().all(|c| c.path == kept)).await?;
    // Copies are as new as today to Windows, so by their dates nothing here is old enough yet.
    let now = std::time::SystemTime::now();
    ensure!(clips::old(&folder, 7, now)?.is_empty(), "clips from today count as old");
    let later = clips::old(&folder, 7, now + Duration::from_secs(8 * 86_400))?;
    ensure!(!later.contains(&kept) && paths.iter().filter(|p| later.contains(p)).count() == 1, "the wrong clips count as old");
    with(window, &mut cx, |o, window, cx| {
        o.favorite(window, cx);
        o.show_only(Filter::All, window, cx);
    })?;
    with(window, &mut cx, |o, _, _| o.pause())?;
    let app = system::front_app();
    Ok(format!("the app that was in front is {}", app.as_deref().unwrap_or("none")))
}

async fn delete(window: Handle, mut cx: AsyncApp) -> Result<String> {
    with(window, &mut cx, |o, window, cx| {
        let trimmed = o.clips.iter().find(|c| c.name.contains("(trimmed)")).cloned();
        trimmed.into_iter().for_each(|c| o.open_clip(c, false, window, cx));
    })?;
    picture(window, &mut cx).await?;
    with(window, &mut cx, |o, window, cx| {
        o.start_typing(Typing::Clip, window, cx);
        o.typing = Some((Typing::Clip, "Best (trimmed)".into()));
    })?;
    press(window, &mut cx, "enter").await?;
    until(window, &mut cx, |o| o.current.as_ref().is_some_and(|c| c.item.name == "Best (trimmed)")).await.context("renaming the clip")?;
    let path = with(window, &mut cx, |o, _, _| o.current.as_ref().map(|c| c.item.path.clone()))?.context("no clip is open")?;
    picture(window, &mut cx).await?;
    let marks = || crate::clips::note(&path, crate::clips::MARKS).unwrap_or_default();
    with(window, &mut cx, |o, window, cx| {
        o.current.iter_mut().for_each(|c| c.marks = vec![(100, 600)]);
        o.edit_mark(0, window, cx);
        o.move_trim(false, 0.4, window, cx);
        o.confirm_trim(window, cx);
    })?;
    ensure!(marks().starts_with("100-4"), "the changed bookmark was kept as \"{}\"", marks());
    with(window, &mut cx, |o, window, cx| {
        o.edit_mark(0, window, cx);
        o.finish_mark(false, window, cx);
    })?;
    ensure!(marks().is_empty(), "the removed bookmark is still there");
    // Only ever the clip that the test made itself.
    ensure!(path.starts_with(std::env::temp_dir()) && path.to_string_lossy().contains("(trimmed)"), "the trimmed clip isn't the one that's open");
    with(window, &mut cx, |o, window, cx| o.delete(window, cx))?;
    until(window, &mut cx, |o| !o.clips.iter().any(|c| c.path == path)).await?;
    ensure!(!path.exists(), "the file is still in the folder");
    Ok(String::new())
}

async fn open_often(report: Report, mut cx: AsyncApp) -> Result<String> {
    let mut took = Vec::new();
    let (meter, mut graphics) = (Meter::new(std::process::id())?, Vec::new());
    for i in 1..=20 {
        let window = open(&mut cx).await.with_context(|| format!("opening number {i}"))?;
        took.extend(with(window, &mut cx, |o, _, _| o.timing.first_drawn.get())?.map(|d| d.as_secs_f64() * 1000.));
        pause(&cx, 200).await;
        if i % 5 == 0 {
            graphics.push(format!("{:.0}", meter.graphics_mb()));
        }
        cx.update(ui::toggle);
        ensure!(cx.update(|cx| cx.global::<State>().window.is_none()), "closing number {i} left it open");
        pause(&cx, 150).await;
    }
    report.note("Interface: graphics memory at every fifth opening", &format!("{} MB", graphics.join(", ")));
    report.note("Interface: from asking for the overlay to its first drawing", &times(took));
    Ok(String::new())
}
