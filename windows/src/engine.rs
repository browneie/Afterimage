use crate::{
    audio::{AudioCapture, Kind},
    clips,
    capture::{Capture, Options, Target, ask_for_no_border, screenshot},
    encoder::start_media_foundation,
    inputs::Watcher,
    logic::Marks,
    obs::Hook,
    media::Frame,
    replay::{Recorder, Replay, Retries},
    settings::{Settings, Source},
    system::{self, AppWindow, Shared, active_monitor, free_space, front_app, local_time, now},
};
use anyhow::{Context, Result, ensure};
use std::{
    collections::HashSet,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering::Relaxed},
        mpsc::{Receiver, RecvTimeoutError, Sender, channel},
    },
    thread::JoinHandle,
    time::{Duration, Instant},
};
use windows::Win32::{
    Foundation::HWND,
    System::Com::{COINIT_MULTITHREADED, CoInitializeEx},
};

/// A recording ends with this much room left on the drive, enough to finish the file.
const RESERVE: u64 = 500_000_000;
/// A session can go on unnoticed for hours, so it leaves more.
const SESSION_RESERVE: u64 = 10_000_000_000;

pub enum Command {
    Replay(bool),
    /// Starts a recording, or stops the one that's running.
    Record,
    Save,
    Screenshot,
    Change(Settings),
    /// Capture number `.0` broke.
    Failed(u64, String),
    SoundFailed(u64, Kind, String),
    /// The file couldn't be written any further.
    RecordingFailed(Box<Recorder>, String),
    /// The same for a session, or the picture changed its size, which needs a new file.
    SessionEnded(Box<Session>, String),
    /// OBS's hook is in the game with this name, or why it isn't.
    Hooked(String, Result<Hook>),
    /// Stops everything, finishing a recording, and answers when that's done.
    Quit(Sender<()>),
}

pub enum Event {
    Saved(PathBuf, f64),
    Recorded(PathBuf, f64),
    /// A whole session, and how many bookmarks it has.
    Session(PathBuf, f64, usize),
    Bookmarked(f64),
    Screenshot(PathBuf),
    Error(String),
}

#[derive(Clone, Default, PartialEq)]
pub struct Status {
    pub replay_on: bool,
    pub buffered: f64,
    /// Seconds recorded so far, while recording.
    pub recording: Option<f64>,
    pub info: String,
}

/// Everything since Instant Replay was turned on, written as it happens.
// shortcut: Windows shutting down in the middle loses it, as the file's index comes last; write the index in pieces if that happens to anyone.
pub struct Session {
    recorder: Recorder,
    marks: Marks,
    game: Option<String>,
}

/// What the capture threads write to.
struct Sink {
    replay: Replay,
    replay_on: bool,
    recorder: Option<Recorder>,
    session: Option<Session>,
    /// Set to get a keyframe next.
    key: Arc<AtomicBool>,
    /// When each sound track began.
    origins: Vec<(&'static str, i64)>,
}

struct Running {
    capture: Capture,
    /// The window that's captured, when it's not a whole screen.
    window: Option<isize>,
    /// Whether that window fills its screen, which is captured another way.
    fills: bool,
    /// Whether it's a game by itself, through OBS's hook.
    hooked: bool,
    sounds: Vec<(Kind, AudioCapture)>,
    settings: Settings,
    started: Instant,
}

/// Runs capture on a thread of its own. Everything that starts or stops it goes through that thread, one at a time.
pub struct Engine {
    send: Sender<Command>,
    sink: Arc<Mutex<Sink>>,
    info: Arc<Mutex<String>>,
}

impl Engine {
    pub fn start(settings: Settings, folder: PathBuf, on_event: impl Fn(Event) + Send + Sync + 'static) -> Self {
        let sink = Arc::new(Mutex::new(Sink {
            replay: Replay::new(settings.replay_seconds),
            replay_on: false,
            recorder: None,
            session: None,
            key: Arc::default(),
            origins: Vec::new(),
        }));
        let (send, commands) = channel();
        let info = Arc::new(Mutex::new(String::new()));
        let mut worker = Worker {
            send: send.clone(),
            sink: sink.clone(),
            info: info.clone(),
            settings,
            folder,
            on_event: Arc::new(on_event),
            running: None,
            hook: None,
            tried: HashSet::new(),
            mute_apps: Vec::new(),
            number: 0,
            watched: Instant::now(),
            retries: Retries::default(),
            retry_at: None,
            given: HashSet::new(),
            keys: None,
            recording_game: None,
            game: None,
            saves: Vec::new(),
        };
        std::thread::spawn(move || worker.run(commands));
        Self { send, sink, info }
    }

    pub fn send(&self, command: Command) {
        let _ = self.send.send(command);
    }

    pub fn status(&self) -> Status {
        let info = self.info.lock().unwrap().clone();
        let s = self.sink.lock().unwrap();
        // What the save shortcut would get.
        let buffered = match &s.session {
            Some(session) => session.recorder.elapsed(now()).min(s.replay.seconds as f64),
            None => s.replay.buffered(),
        };
        Status { replay_on: s.replay_on, buffered, recording: s.recorder.as_ref().map(|r| r.elapsed(now())), info }
    }

    /// What the replay's footage takes, without the room around it.
    pub fn replay_bytes(&self) -> usize {
        self.sink.lock().unwrap().replay.bytes()
    }

    /// Finishes a recording and clips that are being saved before it returns.
    pub fn quit(&self) {
        let (send, done) = channel();
        self.send(Command::Quit(send));
        let _ = done.recv_timeout(Duration::from_secs(20));
    }
}

struct Worker {
    send: Sender<Command>,
    sink: Arc<Mutex<Sink>>,
    info: Arc<Mutex<String>>,
    settings: Settings,
    folder: PathBuf,
    on_event: Arc<dyn Fn(Event) + Send + Sync>,
    running: Option<Running>,
    /// The game that's recorded by itself.
    hook: Option<Arc<Hook>>,
    /// Games that were tried already, so each is only tried once.
    tried: HashSet<u32>,
    /// Apps whose sound Windows doesn't give, which aren't tried again.
    mute_apps: Vec<Kind>,
    /// Goes up with every start, so a failure of an earlier capture isn't blamed on this one.
    number: u64,
    watched: Instant,
    retries: Retries,
    retry_at: Option<Instant>,
    /// Names already given out: a clip that's still being saved has no file under its name yet.
    given: HashSet<PathBuf>,
    saves: Vec<JoinHandle<()>>,
    /// The last game with its own settings that was in front, until it closes.
    game: Option<String>,
    /// While key presses are remembered.
    keys: Option<Arc<Watcher>>,
    /// The game the recording that's running began in.
    recording_game: Option<String>,
}

impl Worker {
    fn run(&mut self, commands: Receiver<Command>) {
        // Fails only when the thread was set up already, and then it's usable as it is.
        let _ = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        ask_for_no_border();
        if let Err(e) = start_media_foundation() {
            self.error("Windows' media features can't be used", e);
        }
        if self.settings.replay_on {
            self.replay(true);
        }
        loop {
            let retry = self.retry_at.map_or(Duration::MAX, |t| t.saturating_duration_since(Instant::now()));
            let check = if self.writes() { Duration::from_secs(2) } else { Duration::MAX };
            let watch = if self.watches() { Duration::from_secs(2) } else { Duration::MAX };
            match commands.recv_timeout(retry.min(check).min(watch)) {
                Ok(Command::Replay(on)) => self.replay(on),
                Ok(Command::Record) => self.record(),
                Ok(Command::Save) => self.save(),
                Ok(Command::Screenshot) => self.screenshot(),
                Ok(Command::Change(s)) => self.change(s),
                Ok(Command::Failed(n, why)) if n == self.number && self.running.is_some() => self.broke(why),
                Ok(Command::SoundFailed(n, kind, why)) if n == self.number && self.running.is_some() => self.sound_broke(kind, why),
                Ok(Command::Failed(..) | Command::SoundFailed(..)) => {}
                Ok(Command::RecordingFailed(recorder, why)) => {
                    self.tell(Event::Error(format!("Recording stopped: {why}")));
                    self.finish(*recorder);
                    self.settle();
                }
                Ok(Command::SessionEnded(session, why)) => {
                    // One that can't even begin would fail again and again.
                    let again = session.recorder.seconds() > 2.0;
                    self.finish_session(*session);
                    if again {
                        self.start_session();
                    } else {
                        self.tell(Event::Error(format!("The session stopped: {why}")));
                    }
                }
                Ok(Command::Hooked(app, hook)) => match hook {
                    Ok(hook) => {
                        self.hook = Some(Arc::new(hook)).filter(|_| self.settings.game_capture && self.follows_games());
                        self.settle();
                    }
                    Err(e) => self.tell(Event::Error(format!("{app} is recorded with the rest of the screen: {e:#}"))),
                },
                Ok(Command::Quit(done)) => {
                    self.end_session();
                    self.finish_recording();
                    self.stop();
                    for s in self.saves.drain(..) {
                        let _ = s.join();
                    }
                    let _ = done.send(());
                    return;
                }
                Err(RecvTimeoutError::Timeout) => {
                    if self.retry_at.is_some_and(|t| t <= Instant::now()) {
                        self.retry();
                    }
                }
                Err(RecvTimeoutError::Disconnected) => return,
            }
            if self.watches() && self.watched.elapsed() >= Duration::from_secs(2) {
                self.watched = Instant::now();
                self.watch();
            }
            if self.sink.lock().unwrap().session.is_some() && free_space(&self.folder).is_some_and(|f| f < SESSION_RESERVE) {
                self.tell(Event::Error("The session stopped: less than 10 GB is left on the drive".into()));
                self.end_session();
            }
            let recording = self.sink.lock().unwrap().recorder.is_some();
            if recording && free_space(&self.folder).is_some_and(|f| f < RESERVE) {
                self.tell(Event::Error("Recording stopped: the drive is almost full".into()));
                self.finish_recording();
                self.settle();
            }
        }
    }

    fn tell(&self, event: Event) {
        (self.on_event)(event);
    }

    fn error(&self, what: &str, e: anyhow::Error) {
        self.tell(Event::Error(format!("{what}: {e:#}")));
    }

    fn writes(&self) -> bool {
        let s = self.sink.lock().unwrap();
        s.recorder.is_some() || s.session.is_some()
    }

    fn wanted(&self) -> bool {
        let s = self.sink.lock().unwrap();
        s.replay_on || s.recorder.is_some()
    }

    /// Whether it depends on which apps are open.
    fn watches(&self) -> bool {
        self.running.is_some() && (self.settings.app_sounds || self.settings.game_capture || !self.settings.games.is_empty() || matches!(self.settings.source, Source::App { .. }))
    }

    /// Follows the chosen app and the games with settings of their own as they open and close.
    fn watch(&mut self) {
        let before = self.game.take();
        let front = system::app_in_front().map(|a| a.key).filter(|k| self.settings.games.contains_key(k));
        self.game = front.or_else(|| before.filter(|k| system::apps().iter().any(|a| a.key == *k)));
        let window = self.running.as_ref().and_then(|r| r.window);
        // A window that's captured already stays, also while it's minimized.
        let moved = !window.is_some_and(system::is_open) && self.chosen_app().map(|a| a.window) != window;
        let changed = |r: &Running| r.window.is_some_and(|w| !system::is_minimized(w) && system::fills_screen(HWND(w as _)) != r.fills);
        let moved = moved || self.running.as_ref().is_some_and(changed);
        self.hook = self.hook.take().filter(|h| !h.gone());
        self.settle_again(moved);
        self.hook_game();
        self.watch_sounds();
    }

    /// A chosen screen is recorded as it is.
    fn follows_games(&self) -> bool {
        !matches!(self.settings.source, Source::Screen(_))
    }

    /// Loads OBS's hook into the game in front, on the side as that takes seconds.
    fn hook_game(&mut self) {
        if !self.settings.game_capture || self.hook.is_some() || !self.follows_games() || !system::game_in_front() {
            return;
        }
        let Some(app) = system::app_in_front().filter(|a| matches!(&self.settings.source, Source::Active) || self.chosen_app().is_some_and(|c| c.key == a.key)) else { return };
        let id = system::process_of(app.window);
        self.tried.retain(|id| system::is_running(*id));
        if !self.tried.insert(id) {
            return;
        }
        let (send, fps) = (self.send.clone(), self.settings.fps);
        std::thread::spawn(move || {
            let _ = send.send(Command::Hooked(app.name, Hook::start(id, app.window, fps)));
        });
    }

    /// Gives apps a track of their own when they begin to make sound, until they close.
    fn watch_sounds(&mut self) {
        let Some(r) = self.running.as_mut().filter(|r| r.settings.app_sounds) else { return };
        let gone = |k: &Kind| matches!(k, Kind::App(id, _) if !system::is_running(*id));
        r.sounds.retain(|s| !gone(&s.0));
        self.mute_apps.retain(|k| !gone(k));
        let known: Vec<_> = r.sounds.iter().map(|s| s.0).filter(|k| matches!(k, Kind::App(..))).chain(self.mute_apps.iter().copied()).collect();
        // Asked again in two seconds, and all of it is in the usual sound anyway.
        for kind in crate::audio::new_apps(&known).unwrap_or_default() {
            let started = self.listen(kind);
            match (started, &mut self.running) {
                (Ok(a), Some(r)) => r.sounds.push((kind, a)),
                _ => self.mute_apps.push(kind),
            }
        }
    }

    fn listen(&self, kind: Kind) -> Result<AudioCapture> {
        let (sink, send, number) = (self.sink.clone(), self.send.clone(), self.number);
        AudioCapture::start(
            kind,
            move |origin, index, data| sink.lock().unwrap().sound(kind, origin, index, data),
            move |why| {
                let _ = send.send(Command::SoundFailed(number, kind, why));
            },
        )
    }

    fn chosen_app(&self) -> Option<AppWindow> {
        let Source::App { key, .. } = &self.settings.source else { return None };
        system::apps().into_iter().find(|a| a.key == *key && !system::is_minimized(a.window))
    }

    fn target(&self) -> Target {
        if let Some(app) = self.chosen_app() {
            return Target::Window(HWND(app.window as _));
        }
        let screen = match &self.settings.source {
            Source::Screen(id) => system::screens().into_iter().find(|s| s.1 == *id).map_or_else(system::main_monitor, |s| s.0),
            _ => active_monitor(),
        };
        Target::Screen(screen)
    }

    fn begin(&mut self) -> Result<()> {
        self.keys = self.keys.take().or_else(|| self.settings.keys_held.then(|| Arc::new(Watcher::start())));
        if self.running.is_some() {
            return Ok(());
        }
        self.number += 1;
        let key = {
            let mut s = self.sink.lock().unwrap();
            s.origins.clear();
            s.key.clone()
        };
        let target = self.target();
        let s = &self.settings.during(self.game.as_deref());
        let options = Options {
            target: Shared(target),
            game: self.hook.clone(),
            fps: s.fps,
            codec: s.codec,
            max_height: if s.max_height == 0 { u32::MAX } else { s.max_height },
            quality: s.quality,
            bitrate: s.bitrate,
            effort: s.effort,
            pointer: s.pointer,
            measure: false,
        };
        let (sink, send, number) = (self.sink.clone(), self.send.clone(), self.number);
        let capture = Capture::start(
            &options,
            key,
            move |f| sink.lock().unwrap().frame(&f, &send),
            {
                let send = self.send.clone();
                move |why| {
                    let _ = send.send(Command::Failed(number, why));
                }
            },
        )?;
        let mut sounds = Vec::new();
        for (kind, on) in [(Kind::System, s.system_sound), (Kind::Microphone, s.microphone)] {
            if !on {
                continue;
            }
            match self.listen(kind) {
                Ok(a) => sounds.push((kind, a)),
                // A clip without this sound is better than no clip.
                Err(e) => self.error(&format!("{} sound isn't recorded", kind.name()), e),
            }
        }
        *self.info.lock().unwrap() = capture.info.clone();
        let window = if let Target::Window(w) = target { Some(w.0 as isize) } else { None };
        let fills = matches!(target, Target::Window(w) if system::fills_screen(w));
        self.running = Some(Running { capture, window, fills, hooked: self.hook.is_some(), sounds, settings: s.clone(), started: Instant::now() });
        self.retry_at = None;
        Ok(())
    }

    fn stop(&mut self) {
        if let Some(r) = self.running.take() {
            drop(r.sounds);
            r.capture.stop();
        }
        self.info.lock().unwrap().clear();
    }

    fn replay(&mut self, on: bool) {
        self.sink.lock().unwrap().replay_on = on;
        self.retries = Retries::default();
        if on {
            if let Err(e) = self.begin() {
                self.broke(format!("{e:#}"));
            }
            self.start_session();
        } else {
            self.retry_at = None;
            self.end_session();
            self.sink.lock().unwrap().replay.clear();
            self.settle();
        }
    }

    fn change(&mut self, new: Settings) {
        let changed = new.sessions != self.settings.sessions;
        self.sink.lock().unwrap().replay.seconds = new.replay_seconds;
        let let_go = !new.game_capture || matches!(new.source, Source::Screen(_));
        if self.settings.game_capture != new.game_capture {
            self.tried.clear();
        }
        self.settings = new;
        self.hook = self.hook.take().filter(|_| !let_go);
        if changed {
            self.end_session();
            self.start_session();
        }
        self.settle();
    }

    /// Ends capture when nothing needs it, and starts it again when its settings changed.
    fn settle(&mut self) {
        self.settle_again(false);
    }

    fn settle_again(&mut self, moved: bool) {
        let moved = moved || self.running.as_ref().is_some_and(|r| r.hooked != self.hook.is_some());
        self.watch_keys();
        if !self.wanted() {
            return self.stop();
        }
        // A recording keeps the settings it began with; they change when it ends.
        let recording = self.sink.lock().unwrap().recorder.is_some();
        let settings = self.settings.during(self.game.as_deref());
        if !recording && self.running.as_ref().is_some_and(|r| moved || settings.restarts_capture(&r.settings)) {
            self.end_session();
            self.stop();
            if let Err(e) = self.begin() {
                self.broke(format!("{e:#}"));
            }
            self.start_session();
        }
    }

    /// Only while something is recorded that could show them.
    fn watch_keys(&mut self) {
        let wanted = self.settings.keys_held && self.wanted();
        if wanted != self.keys.is_some() {
            self.keys = wanted.then(|| Arc::new(Watcher::start()));
        }
    }

    /// Starts keeping everything on the drive, when that's on and Instant Replay is too.
    fn start_session(&mut self) {
        let wanted = self.settings.sessions && { let s = self.sink.lock().unwrap(); s.replay_on && s.session.is_none() };
        if !wanted {
            return;
        }
        let game = front_app();
        let ready = (|| {
            ensure!(free_space(&self.folder).is_none_or(|f| f >= SESSION_RESERVE), "less than 10 GB is left on the drive");
            let folder = self.folder.join(clips::SESSIONS);
            std::fs::create_dir_all(&folder).context("The Sessions folder can't be made")?;
            Ok(self.free_name_in(&folder, "Session", "mp4"))
        })();
        let names = self.running.iter().flat_map(|r| &r.sounds).map(|s| s.0.name()).collect();
        match ready {
            Ok(path) => {
                let mut s = self.sink.lock().unwrap();
                // It's all in the file now, so there's no need to have it in memory too.
                s.replay.clear();
                s.session = Some(Session { recorder: Recorder::new(path, names), marks: Marks::new(), game });
            }
            Err(e) => self.error("Couldn't start a session, so only the usual replay is kept", e),
        }
    }

    fn end_session(&mut self) {
        let session = self.sink.lock().unwrap().session.take();
        if let Some(s) = session {
            self.finish_session(s);
        }
    }

    fn finish_session(&mut self, session: Session) {
        // Nothing was on screen yet.
        if session.recorder.seconds() <= 0.0 {
            return session.recorder.discard();
        }
        let (tell, keys, span) = (self.on_event.clone(), self.keys.clone(), session.recorder.span());
        self.aside(move || {
            tell(match session.recorder.finish() {
                Ok((path, seconds)) => {
                    remember_keys(&path, &keys, span);
                    let marks = crate::logic::marks_in(&session.marks, 0.0, seconds);
                    remember_game(&path, &session.game);
                    let noted = marks.is_empty() || clips::set_note(&path, clips::MARKS, Some(&crate::logic::marks_text(&marks))).is_ok();
                    if noted {
                        Event::Session(path, seconds, marks.len())
                    } else {
                        Event::Error("The session is saved, but this drive can't keep its bookmarks".into())
                    }
                }
                Err(e) => Event::Error(format!("Couldn't finish the session: {e:#}")),
            });
        });
    }

    /// Capture stopped by itself: the graphics driver restarted, or the screen went away.
    fn broke(&mut self, why: String) {
        let ran = self.running.as_ref().map(|r| r.started.elapsed());
        // The chosen app was closed, which isn't a fault. The whole screen is captured until it's back.
        let closed = self.running.as_ref().and_then(|r| r.window).is_some_and(|w| !system::is_open(w));
        // The same goes for a game, and one whose pictures can't be used is recorded with the screen.
        let game = self.hook.take();
        if game.as_ref().is_some_and(|g| !g.gone()) {
            self.tell(Event::Error(format!("The game is recorded with the rest of the screen: {why}")));
        }
        let closed = closed || game.is_some();
        self.finish_recording();
        self.stop();
        if closed && self.sink.lock().unwrap().replay_on {
            return self.retry();
        }
        if !self.sink.lock().unwrap().replay_on {
            return self.tell(Event::Error(format!("Recording stopped: {why}")));
        }
        match self.retries.next(ran) {
            Some(wait) => {
                if self.retries.first() {
                    self.tell(Event::Error(format!("Instant Replay stopped and will try again: {why}")));
                }
                self.retry_at = Some(Instant::now() + wait);
            }
            None => {
                self.replay(false);
                self.tell(Event::Error(format!("Instant Replay is off, it kept failing: {why}")));
            }
        }
    }

    fn retry(&mut self) {
        self.retry_at = None;
        if self.wanted()
            && let Err(e) = self.begin()
        {
            self.broke(format!("{e:#}"));
        }
    }

    fn sound_broke(&mut self, kind: Kind, why: String) {
        if let Some(r) = &mut self.running {
            r.sounds.retain(|s| s.0 != kind);
        }
        if let Some(r) = &mut self.sink.lock().unwrap().recorder {
            r.lost_sound(kind.name());
        }
        if let Some(s) = &mut self.sink.lock().unwrap().session {
            s.recorder.lost_sound(kind.name());
        }
        self.tell(Event::Error(why));
    }

    fn record(&mut self) {
        if self.sink.lock().unwrap().recorder.is_some() {
            self.finish_recording();
            return self.settle();
        }
        let game = front_app();
        let ready = self.free_name("Recording", "mp4", &game).and_then(|path| {
            ensure!(free_space(&self.folder).is_none_or(|f| f >= RESERVE), "The drive is almost full");
            self.begin()?;
            Ok(path)
        });
        let names = self.running.iter().flat_map(|r| &r.sounds).map(|s| s.0.name()).collect();
        match ready {
            Ok(path) => {
                self.recording_game = game;
                self.sink.lock().unwrap().recorder = Some(Recorder::new(path, names));
            }
            Err(e) => self.error("Couldn't start recording", e),
        }
    }

    fn finish_recording(&mut self) {
        let recorder = self.sink.lock().unwrap().recorder.take();
        if let Some(r) = recorder {
            self.finish(r);
        }
    }

    fn finish(&self, recorder: Recorder) {
        let span = recorder.span();
        match recorder.finish() {
            Ok((path, seconds)) => {
                remember_keys(&path, &self.keys, span);
                remember_game(&path, &self.recording_game);
                self.tell(Event::Recorded(path, seconds));
            }
            Err(e) => self.error("Couldn't finish the recording", e),
        }
    }

    /// Runs on the side, so nothing is missed meanwhile. Quitting waits for it.
    fn aside(&mut self, work: impl FnOnce() + Send + 'static) {
        self.saves.retain(|s| !s.is_finished());
        self.saves.push(std::thread::spawn(work));
    }

    fn save(&mut self) {
        let marked = {
            let mut s = self.sink.lock().unwrap();
            let length = s.replay.seconds;
            s.session.as_mut().map(|s| s.recorder.newest(now(), length).inspect(|m| s.marks.push(*m)))
        };
        match marked {
            Some(Some((from, to))) => return self.tell(Event::Bookmarked((to - from) as f64 / 1000.0)),
            Some(None) => return self.tell(Event::Error("Nothing has been recorded yet.".into())),
            None => {}
        }
        let snapshot = self.sink.lock().unwrap().replay.snapshot();
        let game = front_app();
        let (path, tell, keys) = (self.free_name("Replay", "mp4", &game), self.on_event.clone(), self.keys.clone());
        self.aside(move || {
            let write = || -> Result<_> {
                let path = path?;
                let snapshot = snapshot?;
                let seconds = snapshot.write(&path)?;
                remember_keys(&path, &keys, snapshot.span());
                remember_game(&path, &game);
                Ok((path, seconds))
            };
            tell(match write() {
                Ok((path, seconds)) => Event::Saved(path, seconds),
                Err(e) => Event::Error(format!("Couldn't save the clip: {e:#}")),
            });
        });
    }

    fn screenshot(&mut self) {
        let game = front_app();
        let (path, tell, monitor) = (self.free_name("Screenshot", "png", &game), self.on_event.clone(), Shared(match self.settings.source {
            Source::Screen(_) => match self.target() {
                Target::Screen(m) => m,
                Target::Window(_) => active_monitor(),
            },
            _ => active_monitor(),
        }));
        self.aside(move || {
            let monitor = monitor;
            let _ = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
            let take = || -> Result<_> {
                let path = path?;
                let (pixels, w, h) = screenshot(monitor.0)?;
                crate::system::save_png(&path, &pixels, w, h)?;
                remember_game(&path, &game);
                Ok(path)
            };
            tell(match take() {
                Ok(path) => Event::Screenshot(path),
                Err(e) => Event::Error(format!("Couldn't take a screenshot: {e:#}")),
            });
        });
    }

    /// "Replay 2026-12-30 at 21.04.11.mp4" in the game's folder, with a number when that's taken.
    fn free_name(&mut self, kind: &str, extension: &str, game: &Option<String>) -> Result<PathBuf> {
        let folder = game.as_deref().and_then(clips::folder_name);
        let folder = clips::make_folder(&self.folder, folder.as_deref()).context("The clips folder can't be opened")?;
        Ok(self.free_name_in(&folder, kind, extension))
    }

    fn free_name_in(&mut self, folder: &Path, kind: &str, extension: &str) -> PathBuf {
        let stamp = local_time();
        let name = |n: u32| {
            folder.join(if n == 1 { format!("{kind} {stamp}.{extension}") } else { format!("{kind} {stamp} {n}.{extension}") })
        };
        let path = (1..).map(name).find(|p| !p.exists() && !self.given.contains(p)).unwrap();
        self.given.insert(path.clone());
        path
    }
}

/// Without this the clip only can't show its keys.
fn remember_keys(path: &Path, keys: &Option<Arc<Watcher>>, span: (i64, i64)) {
    if let Some(track) = keys.as_ref().and_then(|k| k.track(span.0, span.1)) {
        let _ = clips::set_note(path, clips::INPUTS, Some(&track.text()));
    }
}

/// Without this the clip only has no game in the list.
fn remember_game(path: &Path, game: &Option<String>) {
    let _ = clips::set_note(path, clips::GAME, game.as_deref());
}

impl Sink {
    fn frame(&mut self, f: &Frame, send: &Sender<Command>) {
        if self.replay_on && self.session.is_none() {
            self.replay.push(f);
        }
        match self.session.as_mut().map(|s| s.recorder.push(f, &self.origins)) {
            Some(Ok(true)) => self.key.store(true, Relaxed),
            Some(Err(e)) => {
                let session = Box::new(self.session.take().unwrap());
                let _ = send.send(Command::SessionEnded(session, format!("{e:#}")));
            }
            _ => {}
        }
        match self.recorder.as_mut().map(|r| r.push(f, &self.origins)) {
            Some(Ok(true)) => self.key.store(true, Relaxed),
            Some(Err(e)) => {
                let recorder = Box::new(self.recorder.take().unwrap());
                let _ = send.send(Command::RecordingFailed(recorder, format!("{e:#}")));
            }
            _ => {}
        }
    }

    fn sound(&mut self, kind: Kind, origin: i64, index: i64, data: &[u8]) {
        let name = kind.name();
        match self.origins.iter_mut().find(|o| o.0 == name) {
            Some(o) => o.1 = origin,
            None => self.origins.push((name, origin)),
        }
        if self.replay_on && self.session.is_none() {
            self.replay.push_sound(name, origin, index, data);
        }
        if let Some(s) = &mut self.session {
            let _ = s.recorder.push_sound(origin, name, index, data);
        }
        if let Some(r) = &mut self.recorder {
            // A full drive shows up on the video too, and is reported there.
            let _ = r.push_sound(origin, name, index, data);
        }
    }
}
