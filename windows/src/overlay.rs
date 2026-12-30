use crate::{
    addons_view::Typing,
    controls::*,
    engine::Status,
    inputs::{Place, Track},
    clips,
    convert,
    logic::{self, Choice, Export, Filter, Format, Item, QUALITY_STEPS},
    media::Codec,
    mp4::Clip,
    player::Player,
    settings::{Layout, Shortcut, Source, duration},
    system::{self, Shared},
    ui::{self, State},
    welcome::{Step, Update},
};
use gpui::{
    AnyElement, AsyncWindowContext, Bounds, Context, Div, FocusHandle, FontWeight, Hsla, KeyDownEvent, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent,
    ObjectFit, PathBuilder, Pixels, Render, RenderImage, Role, ScrollHandle, SharedString, Task, Window, canvas, deferred, div, fill, img, point, prelude::*, px, size,
    svg,
};
use std::{
    cmp::Ordering,
    cell::{Cell, RefCell},
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    rc::Rc,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU32, Ordering::Relaxed},
    },
    time::{Duration, Instant, SystemTime},
};

const LOGO: &[u8] = br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 64 64"><path d="M4 14.486A6 6 0 0 1 14.243 10.243L28 24V40L14.243 53.757A6 6 0 0 1 4 49.514Z"/><path d="M60 14.486A6 6 0 0 0 49.757 10.243L36 24V40L49.757 53.757A6 6 0 0 0 60 49.514Z"/></svg>"##;
const NEWEST: usize = 30;
/// Wide enough for "Ctrl+Alt+S" beside the longest name.
const ACTIONS: f32 = 250.;
/// The same for the menu of the Text layout.
const WORDS: f32 = 250.;
const THUMB: f32 = 88.;
/// The room each trim handle takes beside the bar.
const HANDLE: f32 = 8.;

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Section {
    Video,
    Audio,
    Replay,
    Storage,
    Look,
    Phone,
    Addons,
    Shortcuts,
    General,
}

impl Section {
    pub const ALL: [Self; 9] = [Self::Video, Self::Audio, Self::Replay, Self::Storage, Self::Look, Self::Phone, Self::Addons, Self::Shortcuts, Self::General];

    pub fn title(self) -> &'static str {
        match self {
            Self::Video => "Video",
            Self::Audio => "Audio",
            Self::Replay => "Instant Replay",
            Self::Storage => "Storage",
            Self::Look => "Overlay",
            Self::Phone => "Phone",
            Self::Addons => "Add-ons",
            Self::Shortcuts => "Shortcuts",
            Self::General => "General",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Page {
    Clips,
    Settings(Section),
    Welcome(Step),
    /// What's new in this version.
    News,
    /// What was saved during the game that just closed.
    Recap,
}

#[derive(Clone, Copy, PartialEq)]
enum Drag {
    Seek,
    Start,
    End,
}

#[derive(Clone, Copy)]
pub struct Details {
    pub seconds: f64,
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    codec: Codec,
}

/// The clip or screenshot in the player.
pub struct Current {
    pub item: Item,
    pub player: Option<Shared<Player>>,
    pub picture: Option<Arc<RenderImage>>,
    pub error: Option<String>,
    pub position: f64,
    pub playing: bool,
    /// Since when a new picture is expected.
    pub waiting: Option<Instant>,
    /// Whether a picture came since then.
    fresh: bool,
    /// When each frame is first shown, in seconds.
    pub times: Vec<f64>,
    pub marks: logic::Marks,
    /// The keys that were held, when it knows.
    held: Option<Track>,
    /// The names of the sound tracks.
    pub sounds: Vec<String>,
    /// Where to go once the picture of the last move is there, so dragging doesn't pile up moves.
    pub wanted: Option<f64>,
    /// Where a step of one frame goes, while its picture isn't there yet.
    stepping: Option<f64>,
    /// Whether the player is somewhere else for a moment, because Windows ignores a move that's too small.
    detour: bool,
    opened: Instant,
    _loading: Task<()>,
}

/// What the test reads.
#[derive(Default)]
pub struct Timing {
    pub first_drawn: Rc<Cell<Option<Duration>>>,
    /// When each drawing began and the milliseconds it took. Only the test keeps them.
    pub frames: Option<Rc<RefCell<Vec<(Instant, f64)>>>>,
    pub list: Option<f64>,
    pub thumbs: Vec<f64>,
    pub first_picture: Option<f64>,
    pub detours: u32,
}

pub struct Overlay {
    pub focus: FocusHandle,
    pub page: Page,
    /// The drop-down that's open and the row the keyboard is at.
    pub list: Option<(Choice, usize)>,
    /// What can be captured, while that list is open.
    pub sources: Vec<Source>,
    /// The shortcut whose new key is waited for.
    pub choosing: Option<Shortcut>,
    /// The blur preset that's open in the settings.
    pub preset: usize,
    pub typing: Option<(Typing, String)>,
    pub status: Status,
    pub clips: Vec<Item>,
    pub filter: Filter,
    details: HashMap<PathBuf, Details>,
    pub thumbs: HashMap<PathBuf, Arc<RenderImage>>,
    pub current: Option<Current>,
    /// The part to keep, while trimming.
    pub trim: Option<(f64, f64)>,
    /// Whether the clips were asked for, in the layouts that start without them.
    pub gallery: bool,
    /// The clips to delete from the game that closed.
    pub unwanted: HashSet<PathBuf>,
    /// The bookmark the handles are on.
    pub editing: Option<usize>,
    /// The seconds the bar shows, when that's not all of the clip.
    zoom: Option<(f64, f64)>,
    pub saving: bool,
    /// How the part being trimmed is saved.
    pub export: Export,
    /// How far converting is in percent, and what stops it.
    pub converting: Option<(Arc<AtomicU32>, Arc<AtomicBool>)>,
    drag: Option<Drag>,
    ticking: bool,
    pub row: ScrollHandle,
    pub timing: Timing,
    refreshing: Task<()>,
    _status: Task<()>,
    /// Where to draw an arrow, while a full-screen game keeps Windows from showing one.
    pointer: Option<gpui::Point<Pixels>>,
    _pointer: Task<()>,
}

fn follow_pointer(window: &Window, cx: &mut Context<Overlay>) -> Task<()> {
    cx.spawn_in(window, async |this, cx| {
        loop {
            cx.background_executor().timer(Duration::from_millis(15)).await;
            let looked = this.update_in(cx, |o: &mut Overlay, window, cx| {
                let at = system::hidden_pointer().and_then(|p| ui::inside(p, window));
                if at != o.pointer {
                    o.pointer = at;
                    cx.notify();
                }
            });
            if looked.is_err() {
                return;
            }
        }
    })
}

fn arrow(at: gpui::Point<Pixels>) -> impl IntoElement {
    let paint = move |_, _, window: &mut Window, _: &mut gpui::App| {
        let corners = [(0., 0.), (0., 17.5), (4.2, 13.4), (7., 20.), (9.6, 18.9), (6.9, 12.4), (12.6, 12.4)].map(|(x, y)| at + point(px(x), px(y)));
        for (mut path, tint) in [(PathBuilder::fill(), gpui::white()), (PathBuilder::stroke(px(1.1)), gpui::black())] {
            path.add_polygon(&corners, true);
            if let Ok(path) = path.build() {
                window.paint_path(path, tint);
            }
        }
    };
    // Over open lists too.
    deferred(canvas(|_, _, _| (), paint).absolute().size_0()).with_priority(usize::MAX)
}

fn details(clip: &Clip) -> Details {
    let c = clip.config();
    Details { seconds: clip.seconds(), width: c.width, height: c.height, fps: c.fps, codec: c.codec }
}

fn ms(since: Instant) -> f64 {
    since.elapsed().as_secs_f64() * 1000.
}

/// Windows' player lets go of a clip a moment after it's closed, so this tries again for a second.
async fn once_free<T: Send + 'static>(cx: &mut AsyncWindowContext, work: impl Fn() -> anyhow::Result<T> + Send + Sync + 'static) -> anyhow::Result<T> {
    let work = Arc::new(work);
    let mut tries = 0;
    loop {
        let one = work.clone();
        let done = cx.background_spawn(async move { one() }).await;
        tries += 1;
        if done.is_ok() || tries == 5 {
            return done;
        }
        cx.background_executor().timer(Duration::from_millis(200)).await;
    }
}

impl Overlay {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let focus = cx.focus_handle();
        window.focus(&focus, cx);
        // A button that goes away while the keyboard is on it would take Esc and Space along.
        cx.on_focus_lost(window, |o, window, cx| window.focus(&o.focus, cx)).detach();
        cx.observe_global::<State>(|_, cx| cx.notify()).detach();
        // Alt+F4 has to go the same way as the close button.
        window.on_window_should_close(cx, |window, cx| {
            ui::close(window, cx);
            false
        });
        let status = cx.spawn(async |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_millis(500)).await;
                let looked = this.update(cx, |o: &mut Self, cx| {
                    let new = cx.global::<State>().engine.status();
                    // Only what's written on screen is worth drawing again for.
                    let shown = |s: &Status| (s.replay_on, s.buffered as u64, s.recording.map(|r| r as u64), s.info.clone());
                    if shown(&new) != shown(&o.status) || o.converting.is_some() || cx.global::<State>().blur.installing.is_some() || matches!(cx.global::<State>().update, Update::Getting(_)) {
                        o.status = new;
                        cx.notify();
                    }
                });
                if looked.is_err() {
                    return;
                }
            }
        });
        let mut overlay = Self {
            focus,
            page: cx.global_mut::<State>().first_page.take().unwrap_or(Page::Clips),
            list: None,
            sources: Vec::new(),
            choosing: None,
            preset: 0,
            typing: None,
            status: cx.global::<State>().engine.status(),
            clips: Vec::new(),
            filter: Filter::All,
            details: HashMap::new(),
            thumbs: HashMap::new(),
            current: None,
            trim: None,
            gallery: false,
            unwanted: HashSet::new(),
            editing: None,
            zoom: None,
            saving: false,
            export: Export { format: Format::Original, quality: 65, sounds: Vec::new(), blur: None, keys: None },
            converting: None,
            drag: None,
            ticking: false,
            row: ScrollHandle::new(),
            timing: Timing::default(),
            refreshing: Task::ready(()),
            _status: status,
            pointer: None,
            _pointer: follow_pointer(window, cx),
        };
        overlay.refresh(None, window, cx);
        overlay
    }

    /// Reads the folder again and opens `pick`, or the newest clip when the one that's open is gone.
    pub fn refresh(&mut self, pick: Option<PathBuf>, window: &mut Window, cx: &mut Context<Self>) {
        let folder = cx.global::<State>().folder.clone();
        self.refreshing = cx.spawn_in(window, async move |this, cx| {
            let list = cx.background_spawn(async move {
                let started = Instant::now();
                logic::list_clips(&folder).map(|l| (l, ms(started)))
            });
            let (clips, took) = match list.await {
                Ok(l) => l,
                Err(e) => {
                    let _ = cx.update(|_, cx| ui::tell(cx, format!("Couldn't read the clips folder: {e}"), true));
                    return;
                }
            };
            let missing = this.update_in(cx, |o, window, cx| {
                o.timing.list = Some(took);
                o.clips = clips;
                // The last clip of a game or the last favorite can be gone.
                if !o.clips.iter().any(|c| o.filter.shows(c)) {
                    o.filter = Filter::All;
                }
                let has = |p: &Path| o.clips.iter().any(|c| c.path == p);
                o.details.retain(|p, _| has(p));
                o.thumbs.retain(|p, _| has(p));
                let open = o.current.as_ref().is_some_and(|c| has(&c.item.path));
                let next = pick.and_then(|p| o.clips.iter().find(|c| c.path == p)).or(if open { None } else { o.shown().next() }).cloned();
                match next {
                    Some(item) => o.open_clip(item, false, window, cx),
                    None if !open => o.close_clip(window),
                    None => {}
                }
                cx.notify();
                o.shown().take(NEWEST).filter(|c| !o.thumbs.contains_key(&c.path)).cloned().collect::<Vec<_>>()
            });
            for item in missing.unwrap_or_default() {
                let path = item.path.clone();
                let (details, thumb, took) = cx
                    .background_spawn(async move {
                        let started = Instant::now();
                        let details = if item.video { Clip::open(&item.path).ok().map(|c| details(&c)) } else { None };
                        (details, ui::picture(&item.path, 240, 135), ms(started))
                    })
                    .await;
                let kept = this.update(cx, |o, cx| {
                    o.timing.thumbs.push(took);
                    o.details.extend(details.map(|d| (path.clone(), d)));
                    // Without a picture the row keeps the icon it shows meanwhile.
                    o.thumbs.extend(thumb.ok().map(|t| (path, t)));
                    cx.notify();
                });
                if kept.is_err() {
                    return;
                }
            }
        });
    }

    pub fn shown(&self) -> impl Iterator<Item = &Item> {
        self.clips.iter().filter(|c| self.filter.shows(c))
    }

    pub fn show_only(&mut self, filter: Filter, window: &mut Window, cx: &mut Context<Self>) {
        self.filter = filter;
        self.row.set_offset(point(px(0.), px(0.)));
        let pick = self.shown().next().map(|c| c.path.clone());
        self.refresh(pick, window, cx);
    }

    /// Favorites are never deleted by themselves.
    pub fn favorite(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(item) = self.current.as_mut().map(|c| &mut c.item) else { return };
        if let Err(e) = clips::set_note(&item.path, clips::FAVORITE, (!item.favorite).then_some("1")) {
            return ui::tell(cx, format!("Couldn't change that. The drive may not be able to keep favorites: {e}"), true);
        }
        item.favorite = !item.favorite;
        if item.favorite {
            ui::back_up_later(cx);
        }
        self.refresh(None, window, cx);
    }

    fn filters(&self, cx: &mut Context<Self>) -> Div {
        let one = |filter: Filter, name: String, cx: &mut Context<Self>| {
            let on = self.filter == filter;
            let look = button(SharedString::from(format!("filter {name}")), name.clone()).flex_none().px(s(9.)).h(s(21.)).rounded(s(10.5));
            let look = look.flex().items_center().text_size(s(10.)).bg(if on { color(accent()).opacity(0.24) } else { white(0.07) });
            look.aria_toggled(if on { gpui::Toggled::True } else { gpui::Toggled::False })
                .hover(|s| s.bg(white(0.16)))
                .text_color(if on { color(accent()) } else { white(0.8) })
                .child(div().max_w(s(130.)).truncate().child(name))
                .on_click(cx.listener(move |o, _, window, cx| o.show_only(filter.clone(), window, cx)))
        };
        let mut all = div().flex().gap(s(5.)).child(one(Filter::All, "All".into(), cx));
        if self.clips.iter().any(|c| c.favorite) {
            all = all.child(one(Filter::Favorites, "Favorites".into(), cx));
        }
        // shortcut: only the five games played last, until the clips get a page of their own to scroll.
        all.children(logic::games(&self.clips).into_iter().take(5).map(|g| one(Filter::Game(g.clone()), g, cx)))
    }

    fn close_clip(&mut self, window: &mut Window) {
        self.trim = None;
        self.drag = None;
        if let Some(picture) = self.current.take().and_then(|c| c.picture) {
            let _ = window.drop_image(picture);
        }
    }

    pub fn open_clip(&mut self, item: Item, play: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.close_clip(window);
        let (width, height) = self.picture_size(window, cx);
        let max = ((width * window.scale_factor()) as u32, (height * window.scale_factor()) as u32);
        let file = item.clone();
        let loading = cx.spawn_in(window, async move |this, cx| {
            let path = file.path.clone();
            if !file.video {
                let picture = cx.background_spawn(async move { ui::picture(&path, max.0 as i32, max.1 as i32) }).await;
                let _ = this.update(cx, |o, cx| {
                    if let Some(c) = &mut o.current {
                        match picture {
                            Ok(p) => c.picture = Some(p),
                            Err(e) => c.error = Some(format!("Couldn't show this screenshot: {e:#}")),
                        }
                    }
                    cx.notify();
                });
                return;
            }
            // Setting up a player takes long enough to see, so it's done on the side.
            let opened = cx.background_spawn(async move {
                let clip = Clip::open(&path).ok().map(|c| (details(&c), c.times(), c.sounds()));
                (clip, Player::open(&path, max).map(Shared))
            });
            let (clip, player) = opened.await;
            let _ = this.update_in(cx, |o, window, cx| {
                let Some(c) = &mut o.current else { return };
                match player {
                    Ok(p) => {
                        if play {
                            p.play();
                        }
                        c.waiting = Some(Instant::now());
                        c.player = Some(p);
                    }
                    Err(e) => c.error = Some(format!("Couldn't open this clip: {e:#}")),
                }
                if let Some((details, times, sounds)) = clip {
                    c.sounds = sounds.into_iter().map(|s| s.0).collect();
                    c.times = times;
                    o.details.insert(file.path.clone(), details);
                }
                cx.notify();
                o.keep_ticking(window, cx);
            });
        });
        self.current = Some(Current {
            held: clips::note(&item.path, clips::INPUTS).and_then(|t| Track::parse(&t)),
            marks: clips::note(&item.path, clips::MARKS).map(|t| logic::parse_marks(&t)).unwrap_or_default(),
            item,
            player: None,
            picture: None,
            error: None,
            position: 0.,
            playing: false,
            waiting: None,
            fresh: false,
            times: Vec::new(),
            sounds: Vec::new(),
            wanted: None,
            stepping: None,
            detour: false,
            opened: Instant::now(),
            _loading: loading,
        });
        cx.notify();
    }

    /// Looks for a new picture on every frame, but only while one can come. Otherwise nothing is drawn.
    fn keep_ticking(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let busy = self.current.as_ref().is_some_and(|c| c.player.is_some() && (c.playing || c.waiting.is_some() || c.wanted.is_some()));
        if busy && !self.ticking {
            self.ticking = true;
            cx.on_next_frame(window, |o, window, cx| {
                o.ticking = false;
                o.tick(window, cx);
                o.keep_ticking(window, cx);
            });
        }
    }

    fn tick(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let length = self.length();
        let Some(c) = &mut self.current else { return };
        let Some(p) = &mut c.player else { return };
        let before = (c.position, c.playing);
        let picture = p.0.frame();
        let off = c.stepping.filter(|_| !p.playing()).map_or(Ordering::Equal, |to| logic::landed(p.picture_time(), to, &c.times));
        let error = match picture {
            Ok(Some(_)) if c.detour || off.is_ne() => {
                c.fresh = true;
                None
            }
            Ok(Some((pixels, w, h))) => {
                self.timing.first_picture.get_or_insert_with(|| ms(c.opened));
                if let Some(old) = std::mem::replace(&mut c.picture, ui::image(pixels, w, h)) {
                    let _ = window.drop_image(old);
                }
                c.fresh = true;
                cx.notify();
                None
            }
            Ok(None) => p.error(),
            Err(e) => Some(format!("Couldn't play this clip: {e:#}")),
        };
        if error.is_some() {
            c.error = error;
            c.player = None;
            c.playing = false;
            return cx.notify();
        }
        // The moment is only up to date once the player has arrived, which can be after the picture.
        if c.fresh && !p.seeking() {
            c.waiting = None;
            if off.is_eq() {
                c.stepping = None;
            } else if off.is_lt() && p.step(true).is_ok() {
                (c.waiting, c.fresh) = (Some(Instant::now()), false);
            }
        }
        // The same picture as before never comes, for example after a move of less than a frame.
        let patience = match (&c.picture, c.stepping) {
            (None, _) => 20_000,
            (_, Some(_)) => 250,
            _ => 1000,
        };
        c.waiting = c.waiting.filter(|w| w.elapsed() < Duration::from_millis(patience));
        if c.waiting.is_none()
            && let Some(to) = c.stepping.take()
            && c.wanted.is_none()
        {
            self.timing.detours += 1;
            c.wanted = Some(to);
            c.detour = p.seek(if to > length / 2. { 0. } else { length * 0.9 }).is_ok();
            (c.waiting, c.fresh) = (Some(Instant::now()), false);
        }
        if c.waiting.is_none()
            && let Some(to) = c.wanted.take()
        {
            c.detour = false;
            if let Err(e) = p.seek(to) {
                ui::tell(cx, format!("{e:#}"), true);
            }
            (c.waiting, c.fresh) = (Some(Instant::now()), false);
        }
        c.playing = p.playing();
        c.position = c.wanted.or(c.stepping).unwrap_or_else(|| p.position());
        if let Some((from, to)) = self.trim
            && c.playing
            && c.wanted.is_none()
            && c.position >= to
            && to > from
            && to < length
        {
            p.pause();
            c.playing = false;
        }
        if before != (c.position, c.playing) {
            cx.notify();
        }
    }

    pub fn details(&self) -> Option<Details> {
        self.details.get(&self.current.as_ref()?.item.path).copied()
    }

    pub fn length(&self) -> f64 {
        self.details().map_or(0., |d| d.seconds)
    }

    pub fn seek(&mut self, to: f64, window: &mut Window, cx: &mut Context<Self>) {
        let Some(d) = self.details() else { return };
        // Just before the end, where there's still a picture.
        let to = to.clamp(0., (d.seconds - 0.5 / d.fps.max(1) as f64).max(0.));
        if let Some(c) = &mut self.current {
            (c.wanted, c.position) = (Some(to), to);
        }
        cx.notify();
        self.keep_ticking(window, cx);
    }

    pub fn pause(&mut self) {
        if let Some(c) = &mut self.current
            && let Some(p) = &c.player
        {
            p.pause();
            c.playing = false;
        }
    }

    pub fn toggle_play(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(c) = &self.current else { return };
        let Some(p) = &c.player else { return };
        if c.playing {
            self.pause();
            return cx.notify();
        }
        let (from, to) = self.trim.unwrap_or((0., self.length()));
        if p.ended() || c.position < from - 0.05 || c.position >= to - 0.05 {
            self.seek(from, window, cx);
        }
        if let Some(c) = &mut self.current
            && let Some(p) = &c.player
        {
            p.play();
            (c.playing, c.fresh) = (true, false);
            c.waiting = c.waiting.or(if c.wanted.is_none() { Some(Instant::now()) } else { None });
        }
        cx.notify();
        self.keep_ticking(window, cx);
    }

    pub fn step(&mut self, forward: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.pause();
        let length = self.length();
        // A held key sends steps faster than pictures come.
        if let Some(c) = &mut self.current
            && c.waiting.is_none()
            && c.wanted.is_none()
            && let Some(p) = &c.player
            && let Some(to) = logic::step(c.position, forward, &c.times, length)
        {
            if let Err(e) = p.step(forward) {
                ui::tell(cx, format!("{e:#}"), true);
            }
            (c.waiting, c.stepping, c.fresh) = (Some(Instant::now()), Some(to), false);
            cx.notify();
            self.keep_ticking(window, cx);
        }
    }

    pub fn begin_trim(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.trim.is_none() && !self.saving && self.length() > 0. {
            self.pause();
            self.trim = Some((0., self.length()));
            // Only offered for clips that know them.
            self.export.keys = self.export.keys.filter(|_| self.current.as_ref().is_some_and(|c| c.held.is_some()));
            self.export.sounds = self.current.as_ref().map_or(Vec::new(), |c| logic::usual_sounds(c.sounds.iter().map(String::as_str)));
            window.focus(&self.focus, cx);
            cx.notify();
        }
    }

    pub fn stop_converting(&mut self) {
        if let Some((_, stop)) = &self.converting {
            stop.store(true, Relaxed);
        }
    }

    /// Under the player while trimming: what to save the part as. While that's converted: how far it is.
    fn export_row(&self, cx: &mut Context<Self>) -> Div {
        let row = div().flex().flex_wrap().items_center().gap(s(5.)).px(s(10.)).py(s(7.)).text_size(s(10.));
        if let Some((done, _)) = &self.converting {
            let done = done.load(Relaxed);
            let bar = div().flex_1().h(s(4.)).rounded_full().bg(white(0.1)).child(div().h_full().rounded_full().bg(color(accent())).w(gpui::relative(done as f32 / 100.)));
            let text = div().w(s(110.)).text_color(muted()).child(format!("{} {done}%", if self.export.blurs().is_some() && done < 90 { "Blurring" } else { "Converting" }));
            return row.child(text).child(bar).child(chip("stop", "Stop", glyph::CLOSE).on_click(cx.listener(|o, _, _, _| o.stop_converting())));
        }
        if self.trim.is_none() {
            return row.p(px(0.));
        }
        if self.editing.is_some() {
            let clip = chip("mark-clip", "Make a clip of it", glyph::TRIM).on_click(cx.listener(|o, _, _, cx| {
                o.editing = None;
                cx.notify();
            }));
            let remove = chip("mark-remove", "Remove bookmark", glyph::DELETE).on_click(cx.listener(|o, _, window, cx| o.finish_mark(false, window, cx)));
            return row.child(div().text_color(muted()).child("Drag the ends of the bookmark")).child(clip).child(remove);
        }
        let pill = |id: String, name: String, on: bool| {
            let look = button(SharedString::from(id), name.clone()).flex().items_center().px(s(9.)).h(s(21.)).rounded(s(10.5)).hover(|s| s.bg(white(0.16)));
            let look = look.aria_toggled(if on { gpui::Toggled::True } else { gpui::Toggled::False }).child(name);
            look.bg(if on { color(accent()).opacity(0.24) } else { white(0.07) }).text_color(if on { color(accent()) } else { white(0.8) })
        };
        let words = |text: &'static str| div().pl(s(4.)).text_color(muted()).child(text);
        let large = self.details().is_some_and(|d| logic::uhd_size(d.width, d.height).is_none());
        let mut row = row.child(words("Save as"));
        for f in Format::ALL.into_iter().filter(|f| *f != Format::Uhd || !large) {
            let one = pill(format!("format {f:?}"), f.name().into(), self.export.format == f);
            row = row.child(one.on_click(cx.listener(move |o, _, _, cx| {
                o.export.format = f;
                cx.notify();
            })));
        }
        if self.export.format.encodes() {
            row = row.child(words("Quality"));
            for (quality, name) in QUALITY_STEPS {
                let one = pill(format!("quality {quality}"), name.into(), self.export.quality == quality);
                row = row.child(one.on_click(cx.listener(move |o, _, _, cx| {
                    o.export.quality = quality;
                    cx.notify();
                })));
            }
        }
        let sounds = self.current.as_ref().map(|c| c.sounds.clone()).unwrap_or_default();
        let sounds = if self.export.format == Format::Gif { Vec::new() } else { sounds };
        if !sounds.is_empty() {
            row = row.child(words("Sound"));
        }
        for (i, name) in sounds.into_iter().enumerate() {
            let volume = self.export.sounds.get(i).copied().unwrap_or(100);
            let set = |id: &str, name: String, on: bool, to: u32| {
                pill(format!("{id} {i}"), name, on).on_click(cx.listener(move |o, _, _, cx| {
                    if let Some(v) = o.export.sounds.get_mut(i) {
                        *v = to;
                        cx.notify();
                    }
                }))
            };
            row = row.child(set("sound", name, volume > 0, if volume > 0 { 0 } else { 100 }));
            if volume > 0 {
                row = row.child(set("volume", format!("{volume}%"), volume != 100, logic::next_volume(volume)).tooltip(tip("Volume")));
            }
        }
        if self.export.format.extension() == "mp4" && self.current.as_ref().is_some_and(|c| c.held.is_some()) {
            row = row.child(words("Keys"));
            for place in std::iter::once(None).chain(Place::ALL.map(Some)) {
                let one = pill(format!("keys {place:?}"), place.map_or("Off", Place::name).into(), self.export.keys == place);
                row = row.child(one.on_click(cx.listener(move |o, _, _, cx| {
                    o.export.keys = place;
                    cx.notify();
                })));
            }
        }
        let state = cx.global::<State>();
        if state.blur.installed && self.export.format != Format::Mp3 && !state.settings.blur_presets.is_empty() {
            let presets = state.settings.blur_presets.clone();
            row = row.child(words("Blur"));
            for (i, preset) in std::iter::once(None).chain(presets.into_iter().map(Some)).enumerate() {
                let on = self.export.blur.as_ref().map(|p| &p.name) == preset.as_ref().map(|p| &p.name);
                let one = pill(format!("blur {i}"), preset.as_ref().map_or("Off".into(), |p| p.name.clone()), on);
                row = row.child(one.on_click(cx.listener(move |o, _, _, cx| {
                    o.export.blur = preset.clone();
                    cx.notify();
                })));
            }
        }
        row
    }

    /// The seconds the bar shows.
    fn view(&self) -> (f64, f64) {
        self.zoom.unwrap_or((0., self.length()))
    }

    /// Puts the handles on a bookmark, with the bar closer up.
    pub fn edit_mark(&mut self, i: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(mark) = self.current.as_ref().and_then(|c| c.marks.get(i).copied()) else { return };
        self.begin_trim(window, cx);
        if self.trim.is_some() {
            self.trim = Some((mark.0 as f64 / 1000., (mark.1 as f64 / 1000.).min(self.length())));
            (self.editing, self.zoom) = (Some(i), Some(logic::around(mark, self.length())));
            self.seek(mark.0 as f64 / 1000., window, cx);
        }
    }

    /// Keeps the bookmark that's being changed where its handles are, or takes it away.
    pub fn finish_mark(&mut self, keep: bool, window: &mut Window, cx: &mut Context<Self>) {
        let (Some(i), Some((from, to)), Some(c)) = (self.editing, self.trim, &mut self.current) else { return };
        if keep {
            c.marks[i] = ((from * 1000.) as i64, (to * 1000.) as i64);
        } else {
            c.marks.remove(i);
        }
        let text = logic::marks_text(&c.marks);
        if let Err(e) = clips::set_note(&c.item.path, clips::MARKS, (!text.is_empty()).then_some(&text)) {
            ui::tell(cx, format!("Couldn't change the bookmark: {e}"), true);
        }
        self.cancel_trim(window, cx);
    }

    pub fn cancel_trim(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        (self.editing, self.zoom) = (None, None);
        self.trim = None;
        self.drag = None;
        window.focus(&self.focus, cx);
        cx.notify();
    }

    pub fn move_trim(&mut self, start: bool, to: f64, window: &mut Window, cx: &mut Context<Self>) {
        let Some(part) = self.trim else { return };
        let part = logic::move_trim(part, start, to, self.length());
        self.trim = Some(part);
        self.pause();
        self.seek(if start { part.0 } else { part.1 }, window, cx);
    }

    /// Saves the part between the handles as a new file. The original stays.
    pub fn confirm_trim(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.editing.is_some() {
            return self.finish_mark(true, window, cx);
        }
        let (Some((from, to)), Some(c)) = (self.trim, &self.current) else { return };
        let source = c.item.path.clone();
        let marks = logic::marks_text(&logic::marks_in(&c.marks, from, to));
        let held = c.held.as_ref().and_then(|t| t.part((from * 1000.) as i64, (to * 1000.) as i64));
        self.pause();
        self.cancel_trim(window, cx);
        self.saving = true;
        let whole = from < 0.05 && to > self.length() - 0.05;
        let mut how = self.export.clone();
        // The way it's set now: it may have been changed since it was picked.
        let presets = &cx.global::<State>().settings.blur_presets;
        how.blur = how.blur.and_then(|b| presets.iter().find(|p| p.name == b.name).cloned());
        let (progress, stop) = (Arc::new(AtomicU32::new(0)), Arc::new(AtomicBool::new(false)));
        self.converting = how.slow().then(|| (progress.clone(), stop.clone()));
        let stopped = stop.clone();
        cx.spawn_in(window, async move |this, cx| {
            // Encoding keeps a thread busy for long, and the shared ones have thumbnails to make.
            let (send, saved) = async_channel::bounded(1);
            std::thread::spawn(move || {
                let save = || {
                    let path = logic::export_path(&source, &how, whole, |p| p.exists());
                    let seconds = convert::export(&source, from, to, &how, &path, |p| progress.store((p * 100.) as u32, Relaxed), &stop)?;
                    let _ = clips::set_note(&path, clips::GAME, clips::note(&source, clips::GAME).as_deref());
                    if let Some(held) = held.filter(|_| how.blur.is_none() && how.draws().is_none()) {
                        let _ = clips::set_note(&path, clips::INPUTS, Some(&held.text()));
                    }
                    // Blur can change how fast it plays.
                    if how.blur.is_none() && !marks.is_empty() {
                        let _ = clips::set_note(&path, clips::MARKS, Some(&marks));
                    }
                    anyhow::Ok((path, seconds))
                };
                let _ = send.send_blocking(save());
            });
            let Ok(saved) = saved.recv().await else { return };
            let _ = this.update_in(cx, |o, window, cx| {
                o.saving = false;
                o.converting = None;
                match saved {
                    // The list only has videos and screenshots.
                    Ok((path, _)) if path.extension().is_some_and(|e| e != "mp4") => {
                        ui::tell(cx, format!("Saved {} next to the clip", path.file_name().unwrap_or_default().to_string_lossy()), false);
                    }
                    Ok((path, seconds)) => {
                        ui::tell(cx, format!("New clip saved, {}", duration(seconds)), false);
                        // Only when nothing else was opened meanwhile.
                        let pick = o.current.as_ref().is_some_and(|c| path.to_string_lossy().starts_with(&*c.item.path.with_extension("").to_string_lossy()));
                        o.refresh(pick.then_some(path), window, cx);
                    }
                    Err(_) if stopped.load(Relaxed) => ui::tell(cx, "Stopped, nothing was saved".into(), false),
                    Err(e) => ui::tell(cx, format!("Couldn't save the clip: {e:#}"), true),
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    /// Gives the open clip the name that was typed.
    pub fn rename(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (Some((Typing::Clip, name)), Some(path)) = (self.typing.take(), self.current.as_ref().map(|c| c.item.path.clone())) else { return };
        self.close_clip(window);
        cx.notify();
        cx.spawn_in(window, async move |this, cx| {
            let old = path.clone();
            let done = once_free(cx, move || Ok(clips::rename(&path, &name)?)).await;
            let _ = this.update_in(cx, |o, window, cx| {
                let new = done.unwrap_or_else(|e| {
                    ui::tell(cx, format!("Couldn't rename the clip: {e:#}"), true);
                    None
                });
                o.refresh(Some(new.unwrap_or(old)), window, cx);
            });
        })
        .detach();
    }

    pub fn delete(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(item) = self.current.as_ref().map(|c| c.item.clone()) else { return };
        self.close_clip(window);
        window.focus(&self.focus, cx);
        cx.notify();
        cx.spawn_in(window, async move |this, cx| {
            let done = once_free(cx, move || system::recycle(&item.path)).await;
            let _ = this.update_in(cx, |o, window, cx| {
                match done {
                    Ok(()) => ui::tell(cx, "Moved to the Recycle Bin".into(), false),
                    Err(e) => ui::tell(cx, format!("Couldn't delete the clip: {e:#}"), true),
                }
                o.refresh(None, window, cx);
            });
        })
        .detach();
    }

    pub fn show(&mut self, page: Page, window: &mut Window, cx: &mut Context<Self>) {
        self.list = None;
        self.sources = Vec::new();
        self.typing = None;
        if self.choosing.is_some() {
            self.choose(None, cx);
        }
        // However it's left, it was seen.
        if matches!(self.page, Page::Welcome(_)) && !cx.global::<State>().settings.welcomed {
            let seen = crate::settings::Settings { welcomed: true, ..cx.global::<State>().settings.clone() };
            ui::change(cx, seen);
        }
        self.page = page;
        self.pause();
        cx.notify();
        if page == Page::Clips {
            window.focus(&self.focus, cx);
        }
    }

    /// Esc: closes the innermost thing that's open.
    pub fn back(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.choosing.is_some() {
            self.choose(None, cx);
        } else if self.typing.take().is_some() || self.list.take().is_some() {
            cx.notify();
        } else if self.trim.is_some() {
            self.cancel_trim(window, cx);
        } else if self.page != Page::Clips {
            self.show(Page::Clips, window, cx);
        } else {
            ui::close(window, cx);
        }
    }

    fn key(&mut self, e: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let k = &e.keystroke;
        if self.choosing.is_some() {
            if let Some(key) = system::pressed_key() {
                self.chose(key, cx);
            }
            window.prevent_default();
            return cx.stop_propagation();
        }
        if k.key == "enter" && self.typing.as_ref().is_some_and(|t| t.0 == Typing::Clip) {
            self.rename(window, cx);
            window.prevent_default();
            return cx.stop_propagation();
        }
        if self.typed(e, cx) {
            window.prevent_default();
            return cx.stop_propagation();
        }
        if k.modifiers.control || k.modifiers.alt || k.modifiers.platform {
            return;
        }
        // Space and Enter belong to the button the keyboard is on.
        let free = self.focus.is_focused(window) && self.clips_shown(cx);
        match (k.key.as_str(), self.list) {
            ("escape", _) => self.back(window, cx),
            ("enter" | "space", Some((choice, at))) => self.pick(choice, at, cx),
            ("tab", _) => {
                self.list = None;
                if k.modifiers.shift { window.focus_prev(cx) } else { window.focus_next(cx) }
            }
            (key, Some((choice, at))) => match logic::move_in_list(at, key, choice.labels().len()) {
                Some(to) => self.list = Some((choice, to)),
                None => return,
            },
            ("space", None) if free => self.toggle_play(window, cx),
            ("enter", None) if free && self.trim.is_some() => self.confirm_trim(window, cx),
            (key @ ("left" | "right"), None) if self.clips_shown(cx) => self.step(key == "right", window, cx),
            _ => return,
        }
        window.prevent_default();
        cx.stop_propagation();
        cx.notify();
    }

    fn drag_to(&mut self, x: f32, width: f32, window: &mut Window, cx: &mut Context<Self>) {
        let (from, until) = self.view();
        let mut to = from + logic::time_at(x, width, until - from);
        if let (Some(Drag::Seek), None, Some(c)) = (self.drag, self.trim, &self.current) {
            to = logic::snap(&c.marks, to, (until - from) * 4. / width.max(1.) as f64);
        }
        match self.drag {
            Some(Drag::Seek) => self.seek(to, window, cx),
            Some(end) => self.move_trim(end == Drag::Start, to, window, cx),
            None => {}
        }
    }

    fn press(&mut self, x: f32, width: f32, clicks: usize, window: &mut Window, cx: &mut Context<Self>) {
        let (handle, near) = (f32::from(s(HANDLE)), 4.);
        if clicks == 2 && self.trim.is_none() {
            let (time, reach) = (logic::time_at(x, width, self.length()), self.length() * 4. / width.max(1.) as f64);
            if let Some(i) = self.current.as_ref().and_then(|c| logic::mark_at(&c.marks, time, reach)) {
                self.drag = None;
                return self.edit_mark(i, window, cx);
            }
        }
        // The handles stand outside the part, so they never cover each other.
        let on = self.trim.and_then(|(from, to)| {
            let (start, end) = self.view();
            let (from, to) = (logic::x_at(from - start, width, end - start), logic::x_at(to - start, width, end - start));
            if (from - handle - near..from + near).contains(&x) {
                Some(Drag::Start)
            } else if (to - near..to + handle + near).contains(&x) {
                Some(Drag::End)
            } else {
                None
            }
        });
        self.drag = Some(on.unwrap_or(Drag::Seek));
        if on.is_none() {
            self.drag_to(x, width, window, cx);
        }
    }

    fn picture_size(&self, window: &Window, cx: &gpui::App) -> (f32, f32) {
        let screen = window.viewport_size();
        // The most it gets, and what stands beside and above it.
        let (most, beside, above) = match cx.global::<State>().settings.layout {
            Layout::Split | Layout::Console => (600., ACTIONS + 10., 0.),
            Layout::Sidebar => (330., 0., 200.),
            Layout::Classic => (600., 0., 60.),
            Layout::Text => (600., WORDS + 80., 0.),
        };
        let width = f32::from(s(most)).min(f32::from(screen.width - s(beside + 90.))).max(f32::from(s(300.)));
        let room = f32::from(screen.height - s(above + 70. + 150. + 66. + 31. + THUMB * 9. / 16. + 20.));
        (width, logic::picture_height(width, self.details().map(|d| (d.width, d.height)), room))
    }

    /// Save replay, record and screenshot.
    fn tiles(&self, cx: &mut Context<Self>) -> [gpui::Stateful<Div>; 3] {
        let st = &self.status;
        let length = cx.global::<State>().settings.replay_seconds;
        let ready = st.buffered as f32 / length.max(1) as f32;
        let (title, caption) = if st.replay_on {
            let sessions = cx.global::<State>().settings.sessions;
            let last = duration(st.buffered);
            if sessions { ("Bookmark", format!("The last {last}")) } else { ("Save replay", format!("Last {last} ready")) }
        } else {
            ("Instant Replay", "Click to turn on".to_string())
        };
        let on = st.replay_on;
        let replay = self.action(title, glyph::VIDEO, color(accent()), on, caption, on.then_some(ready), Shortcut::Save, cx);
        let replay = replay
            .on_click(cx.listener(move |_, _, _, cx| if on { ui::command(cx, Shortcut::Save) } else { ui::replay(cx, true) }))
            .on_mouse_down(MouseButton::Right, cx.listener(move |_, _, _, cx| ui::replay(cx, !on)))
            .when(on, |d| d.tooltip(tip("Right-click to turn Instant Replay off")));
        let on = st.recording.is_some();
        let (title, caption, mark) = if on { ("Stop recording", "Recording…", glyph::STOP) } else { ("Record", "Start recording", glyph::RECORD) };
        let record = self.action(title, mark, color(RECORD), on, caption.into(), None, Shortcut::Record, cx);
        let shot = self.action("Screenshot", glyph::CAMERA, color(SCREENSHOT), false, "Full-res PNG".into(), None, Shortcut::Screenshot, cx);
        [
            replay,
            record.on_click(cx.listener(|_, _, _, cx| ui::command(cx, Shortcut::Record))),
            shot.on_click(cx.listener(|_, _, _, cx| ui::command(cx, Shortcut::Screenshot))),
        ]
    }

    fn foot(&self, cx: &mut Context<Self>) -> Div {
        let foot = div().flex().gap(s(6.)).pt(s(2.));
        foot
            .child(chip("folder", "Clips folder", glyph::FOLDER).flex_1().min_w_0().on_click(cx.listener(|_, _, window, cx| ui::open_folder(None, window, cx))))
            .child(
                icon_chip("settings", "Settings", glyph::SETTINGS)
                    .flex_none()
                    .tooltip(tip("Settings"))
                    .on_click(cx.listener(|o, _, window, cx| o.show(Page::Settings(Section::Video), window, cx))),
            )
            .child(
                icon_chip("quit", "Quit Afterimage", glyph::QUIT)
                    .flex_none()
                    .tooltip(tip("Quit Afterimage"))
                    .on_click(cx.listener(|_, _, _, cx| ui::quit(cx))),
            )
    }

    /// The bar of the Classic layout.
    fn top_bar(&self, cx: &mut Context<Self>) -> Div {
        let tiles = self.tiles(cx).map(|t| t.w(s(180.)));
        let gallery = chip("gallery", if self.gallery { "Hide clips" } else { "Clips" }, glyph::VIDEO).on_click(cx.listener(|o, _, _, cx| o.show_gallery(cx)));
        panel().flex().items_center().gap(s(8.)).children(tiles).child(gallery).child(self.foot(cx).pt(px(0.)))
    }

    /// The menu of the Text layout.
    fn words(&self, cx: &mut Context<Self>) -> Div {
        let st = &self.status;
        let word = |name: String, on: bool| {
            let look = button(SharedString::from(name.clone()), name.clone()).text_size(s(22.)).line_height(s(32.)).font_weight(FontWeight::SEMIBOLD);
            look.text_color(if on { color(accent()) } else { white(0.85) }).hover(|s| s.text_color(gpui::white())).child(name)
        };
        let on = st.replay_on;
        let sessions = cx.global::<State>().settings.sessions;
        let mut menu = div().flex().flex_col().items_start().gap(s(4.)).occlude();
        if on {
            let name = format!("{} {}", if sessions { "Bookmark the last" } else { "Save the last" }, duration(st.buffered));
            menu = menu.child(word(name, true).on_click(cx.listener(|_, _, _, cx| ui::command(cx, Shortcut::Save))));
        }
        let record = st.recording.map_or("Record".to_string(), |t| format!("Stop recording, {}", duration(t)));
        menu.child(word(record, st.recording.is_some()).on_click(cx.listener(|_, _, _, cx| ui::command(cx, Shortcut::Record))))
            .child(word("Screenshot".into(), false).on_click(cx.listener(|_, _, _, cx| ui::command(cx, Shortcut::Screenshot))))
            .child(word("Clips".into(), self.gallery).on_click(cx.listener(|o, _, _, cx| o.show_gallery(cx))))
            .child(word(format!("Instant Replay {}", if on { "on" } else { "off" }), false).on_click(cx.listener(move |_, _, _, cx| ui::replay(cx, !on))))
            .child(word("Settings".into(), false).on_click(cx.listener(|o, _, window, cx| o.show(Page::Settings(Section::Video), window, cx))))
            .child(word("Quit".into(), false).on_click(cx.listener(|_, _, _, cx| ui::quit(cx))))
    }

    /// Shows or hides the clips where the layout starts without them.
    pub fn show_gallery(&mut self, cx: &mut Context<Self>) {
        self.gallery = !self.gallery;
        self.pause();
        cx.notify();
    }

    fn clips_shown(&self, cx: &Context<Self>) -> bool {
        self.page == Page::Clips && (self.gallery || cx.global::<State>().settings.layout.has_clips())
    }

    /// The clips page, as its layout has it.
    fn laid_out(&self, window: &Window, cx: &mut Context<Self>) -> Div {
        let bare = |d: Div| d.bg(gpui::transparent_black()).border_0().shadow(Vec::new());
        let middle = div().absolute().size_full().flex().flex_col().items_center().justify_center().gap(s(12.));
        let clips = self.clips_shown(cx).then(|| self.clip(window, cx));
        match cx.global::<State>().settings.layout {
            Layout::Split => middle.child(div().flex().items_stretch().gap(s(10.)).child(self.actions(cx)).children(clips)),
            Layout::Console => middle.child(panel().p(px(0.)).flex().items_stretch().child(bare(self.actions(cx))).children(clips.map(bare))),
            Layout::Sidebar => {
                let column = div().id("sidebar").flex().flex_col().h_full().overflow_y_scroll().child(bare(self.actions(cx)).w_full()).children(clips.map(bare));
                div().absolute().size_full().flex().justify_end().child(panel().p(px(0.)).rounded(px(0.)).h_full().child(column))
            }
            Layout::Classic => middle.justify_start().pt(s(30.)).child(self.top_bar(cx)).children(clips),
            Layout::Text => div().absolute().size_full().flex().items_center().gap(s(30.)).pl(s(50.)).child(self.words(cx).w(s(WORDS)).flex_none()).children(clips),
        }
    }

    fn actions(&self, cx: &mut Context<Self>) -> Div {
        let st = &self.status;
        let state = cx.global::<State>();
        let sound = (state.settings.system_sound, state.settings.microphone);
        let logo = div().flex().flex_none().items_center().justify_center().size(s(24.)).rounded(s(7.)).bg(color(PANEL)).border_1().border_color(line());
        let mut head = div().flex().items_center().gap(s(8.)).pb(s(6.)).child(logo.child(svg().data(LOGO).size(s(16.)).text_color(gpui::white())));
        head = head.child(div().flex_1().min_w_0().truncate().text_size(s(17.)).font_weight(FontWeight::BOLD).child("Afterimage"));
        if let Some(seconds) = st.recording {
            let dot = div().size(s(7.)).rounded_full().bg(color(RECORD));
            let pill = div().flex().flex_none().items_center().gap(s(6.)).px(s(8.)).py(s(3.)).rounded_full().bg(color(RECORD).opacity(0.22));
            head = head.child(pill.text_color(color(RECORD)).font_family(MONO).text_size(s(11.)).font_weight(FontWeight::BOLD).child(dot).child(duration(seconds)));
        }
        let [replay, record, shot] = self.tiles(cx);
        let info = if st.info.is_empty() { "Not capturing".into() } else { st.info.clone() };
        let sound = match sound {
            (true, true) => "Sound: system + mic",
            (true, false) => "Sound: system",
            (false, true) => "Sound: mic",
            (false, false) => "Sound: off",
        };
        let small = || div().text_size(s(10.5)).line_height(s(14.)).text_color(muted());
        panel()
            .flex()
            .flex_col()
            .flex_none()
            .gap(s(8.))
            .w(s(ACTIONS))
            .child(head)
            .child(replay)
            .child(record)
            .child(shot)
            .child(div().flex_1().min_h(s(10.)))
            .child(small().line_clamp(2).child(info))
            .child(small().child(sound))
            .child(self.foot(cx))
    }

    #[allow(clippy::too_many_arguments)]
    fn action(
        &self,
        title: &'static str,
        mark: &'static str,
        tint: Hsla,
        on: bool,
        caption: String,
        progress: Option<f32>,
        shortcut: Shortcut,
        cx: &Context<Self>,
    ) -> gpui::Stateful<Div> {
        let circle = div().relative().flex().flex_none().items_center().justify_center().size(s(36.)).rounded_full();
        let circle = circle.bg(if on { tint.opacity(0.24) } else { white(0.08) }).children(progress.map(|p| ring(p, tint)));
        let circle = circle.child(icon(mark, s(15.)).text_color(if on { tint } else { white(0.9) }));
        let words = div().flex_1().min_w_0().flex().flex_col();
        let words = words.child(div().truncate().text_size(s(12.)).line_height(s(16.)).font_weight(FontWeight::SEMIBOLD).child(title));
        let words = words.child(div().truncate().text_size(s(10.)).line_height(s(13.)).text_color(muted()).child(caption));
        let keys = ui::keys(cx, shortcut).map(|k| {
            let look = div().flex_none().px(s(4.)).py(s(2.)).rounded(s(4.)).bg(white(0.07)).font_family(MONO).text_size(s(8.)).opacity(0.75);
            look.line_height(s(10.)).child(k)
        });
        button(SharedString::from(format!("{shortcut:?}")), title)
            .flex()
            .items_center()
            .gap(s(7.))
            .p(s(7.))
            .rounded(s(12.))
            .bg(if on { tint.opacity(0.1) } else { white(0.05) })
            .border_color(if on { tint.opacity(0.6) } else { line() })
            .hover(|s| s.bg(white(0.09)))
            .active(|s| s.bg(white(0.2)))
            .child(circle)
            .child(words)
            .children(keys)
    }

    fn clip(&self, window: &Window, cx: &mut Context<Self>) -> Div {
        let (width, height) = self.picture_size(window, cx);
        let current = self.current.as_ref();
        let mut head = div().flex().items_center().gap(s(5.)).h(s(32.));
        let mut words = div().flex_1().min_w_0().flex().flex_col();
        let name = current.map_or("Recent clips".to_string(), |c| c.item.name.clone());
        words = words.child(match self.field(Typing::Clip) {
            Some(field) => div().flex().child(field),
            None => div().truncate().text_size(s(13.)).line_height(s(17.)).font_weight(FontWeight::SEMIBOLD).child(name),
        });
        if let Some(c) = current {
            let mut about = vec![logic::ago(c.item.modified.elapsed().unwrap_or_default().as_secs())];
            if let Some(d) = self.details() {
                about.extend([duration(d.seconds), format!("{}×{}", d.width, d.height), d.codec.name().into()]);
            }
            about.push(logic::size(c.item.bytes));
            about.extend(c.item.game.clone());
            words = words.child(div().truncate().text_size(s(10.5)).line_height(s(14.)).text_color(muted()).child(about.join(" · ")));
            head = head.child(icon(if c.item.video { glyph::VIDEO } else { glyph::CAMERA }, s(13.)).text_color(color(if c.item.video { accent() } else { SCREENSHOT })));
        }
        head = head.child(words);
        if let Some(c) = current {
            if c.item.video {
                let ready = self.trim.is_none() && !self.saving && self.length() > 0.;
                let trim = chip("trim", if self.saving { "Saving…" } else { "Trim or convert" }, glyph::TRIM).flex_none().when(!ready, |d| d.opacity(0.5));
                head = head.child(trim.on_click(cx.listener(|o, _, window, cx| o.begin_trim(window, cx))));
            }
            let (star, name) = if c.item.favorite { (glyph::STARRED, "Not a favorite any more") } else { (glyph::STAR, "Favorite: never deleted by itself") };
            let star = icon_chip("favorite", name, star).flex_none().tooltip(tip(name)).when(c.item.favorite, |d| d.text_color(color(accent())));
            head = head.child(star.on_click(cx.listener(|o, _, window, cx| o.favorite(window, cx))));
            let rename = icon_chip("rename", "Rename", glyph::RENAME).flex_none().tooltip(tip("Rename")).when(self.saving, |d| d.opacity(0.5));
            head = head.child(rename.on_click(cx.listener(|o, _, window, cx| {
                if !o.saving {
                    o.start_typing(Typing::Clip, window, cx);
                }
            })));
            let path = c.item.path.clone();
            let folder = icon_chip("show", "Show folder", glyph::FOLDER).flex_none().tooltip(tip("Show folder"));
            head = head.child(folder.on_click(cx.listener(move |_, _, window, cx| ui::open_folder(Some(path.clone()), window, cx))));
            let delete = icon_chip("delete", "Move to the Recycle Bin", glyph::DELETE).flex_none().tooltip(tip("Move to the Recycle Bin"));
            head = head.child(delete.on_click(cx.listener(|o, _, window, cx| o.delete(window, cx))));
        }
        head = head.child(round("close", "Close (Esc)", glyph::CLOSE, 28.).on_click(cx.listener(|_, _, window, cx| ui::close(window, cx))));

        let mut stage = div().id("stage").flex().flex_col().items_center().justify_center().gap(s(6.)).w(px(width)).h(px(height)).bg(gpui::black());
        stage = match current {
            Some(Current { error: Some(e), .. }) => stage.child(div().px(s(30.)).text_center().text_size(s(11.5)).text_color(muted()).child(e.clone())),
            Some(Current { picture: Some(p), .. }) => stage.child(img(p.clone()).size_full().object_fit(ObjectFit::Contain)),
            Some(_) => stage,
            None => {
                let text = div().text_size(s(11.5)).text_color(muted()).child("Clips and screenshots you save show up here.");
                stage.child(icon(glyph::VIDEO, s(26.)).text_color(muted())).child(text)
            }
        };
        let video = current.is_some_and(|c| c.item.video);
        if video {
            stage = stage.on_click(cx.listener(|o, _, window, cx| o.toggle_play(window, cx)));
        }
        let player = div().overflow_hidden().rounded(s(12.)).border_1().border_color(line()).bg(gpui::black()).child(stage);
        let player = player.when(video, |d| d.child(self.player_controls(cx)).child(self.export_row(cx)));
        let marked = current.is_some_and(|c| !c.marks.is_empty()) && self.trim.is_none();
        let hint = if marked && self.typing.is_none() {
            "Highlighted: your bookmarks. Click the start of one to jump there, double-click to change it"
        } else if self.field(Typing::Clip).is_some() {
            "Enter keeps the name · Esc doesn't"
        } else if video { "Space to play or pause · ← → to step a frame" } else { " " };
        let mut row = div().id("clips").flex().gap(s(7.)).w(px(width)).overflow_x_scroll().track_scroll(&self.row);
        for (i, item) in self.shown().take(NEWEST).enumerate() {
            row = row.child(self.thumb(i, item, cx));
        }
        panel()
            .flex()
            .flex_col()
            .flex_none()
            .gap(s(10.))
            .child(head)
            .child(player)
            .child(div().text_size(s(10.)).line_height(s(13.)).text_color(muted()).child(hint))
            .when(self.clips.iter().any(|c| c.favorite || c.game.is_some()), |d| d.child(self.filters(cx)))
            .when(!self.clips.is_empty(), |d| d.child(row))
    }

    /// The clips from the game that just closed, to keep or delete.
    fn recap(&self, height: f32, cx: &mut Context<Self>) -> Div {
        let (game, paths) = cx.global::<State>().recap.clone().unwrap_or_default();
        let clips: Vec<_> = self.clips.iter().filter(|c| paths.contains(&c.path)).cloned().collect();
        let mut rows = div().id("recap").flex_1().min_h_0().overflow_y_scroll().flex().flex_col().gap(s(6.));
        for (i, item) in clips.iter().enumerate() {
            let keep = !self.unwanted.contains(&item.path);
            let tick = div().flex().flex_none().items_center().justify_center().size(s(18.)).rounded_full().border_1();
            let tick = tick.border_color(if keep { color(accent()) } else { muted() }).when(keep, |d| d.bg(color(accent())).child(icon(glyph::CHECK, s(10.)).text_color(gpui::black())));
            let path = item.path.clone();
            let line = button(("keep", i), format!("{}, {}", item.name, if keep { "kept" } else { "deleted" })).flex().flex_1().min_w_0().items_center().gap(s(10.)).p(s(6.)).rounded(s(8.));
            let line = line.hover(|s| s.bg(white(0.06))).opacity(if keep { 1. } else { 0.5 }).child(tick);
            let line = line.child(div().flex_1().min_w_0().truncate().text_size(s(12.)).child(item.name.clone())).on_click(cx.listener(move |o, _, _, cx| {
                if !o.unwanted.remove(&path) {
                    o.unwanted.insert(path.clone());
                }
                cx.notify();
            }));
            rows = rows.child(div().flex().items_center().gap(s(6.)).child(self.thumb(i, item, cx)).child(line));
        }
        let gone = clips.iter().filter(|c| self.unwanted.contains(&c.path)).count();
        let name = if gone == 0 { "Keep all".to_string() } else { format!("Delete {gone}, keep {}", clips.len() - gone) };
        let tint = color(if gone == 0 { accent() } else { RECORD });
        let done = button("recap-done", name.clone()).px(s(14.)).py(s(7.)).rounded(s(8.)).bg(tint.opacity(0.35)).text_size(s(12.)).font_weight(FontWeight::SEMIBOLD).child(name);
        panel()
            .w(s(480.))
            .max_h(px(height))
            .flex()
            .flex_col()
            .gap(s(10.))
            .child(div().text_size(s(18.)).line_height(s(24.)).font_weight(FontWeight::BOLD).child(game))
            .child(div().text_size(s(11.)).text_color(muted()).child(format!("You saved {}. Untick the ones you don't want.", logic::count(clips.len(), "clip"))))
            .child(rows)
            .child(div().flex().justify_end().child(done.on_click(cx.listener(|o, _, window, cx| o.finish_recap(window, cx)))))
    }

    /// Moves the ones that aren't wanted to the Recycle Bin.
    pub fn finish_recap(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let paths = cx.global_mut::<State>().recap.take().map_or(Vec::new(), |r| r.1);
        let gone: Vec<_> = std::mem::take(&mut self.unwanted).into_iter().filter(|p| paths.contains(p)).collect();
        if self.current.as_ref().is_some_and(|c| gone.contains(&c.item.path)) {
            self.close_clip(window);
        }
        self.show(Page::Clips, window, cx);
        if gone.is_empty() {
            return;
        }
        cx.spawn_in(window, async move |this, cx| {
            let count = gone.len();
            let done = once_free(cx, move || gone.iter().filter(|p| p.exists()).try_for_each(|p| system::recycle(p))).await;
            let _ = this.update_in(cx, |o, window, cx| {
                match done {
                    Ok(()) => ui::tell(cx, format!("Moved {} to the Recycle Bin", logic::count(count, "clip")), false),
                    Err(e) => ui::tell(cx, format!("Couldn't delete them all: {e:#}"), true),
                }
                o.refresh(None, window, cx);
            });
        })
        .detach();
    }

    fn thumb(&self, i: usize, item: &Item, cx: &mut Context<Self>) -> AnyElement {
        let on = self.current.as_ref().is_some_and(|c| c.item.path == item.path);
        let tint = color(if item.video { accent() } else { SCREENSHOT });
        let mark = if item.video { glyph::VIDEO } else { glyph::CAMERA };
        let frame = div().relative().flex().items_center().justify_center().w(s(THUMB)).h(s(THUMB * 9. / 16.)).overflow_hidden().rounded(s(7.));
        let mut frame = frame.bg(white(0.06)).border_color(if on { tint } else { line() }).when(on, |d| d.border_2()).when(!on, |d| d.border_1());
        frame = match self.thumbs.get(&item.path) {
            Some(t) => frame.child(img(t.clone()).size_full().rounded(s(6.)).object_fit(ObjectFit::Cover)),
            None => frame.child(icon(mark, s(14.)).text_color(muted())),
        };
        if let Some(d) = self.details.get(&item.path) {
            let length = div().absolute().right(s(3.)).bottom(s(3.)).px(s(3.5)).rounded_full().bg(gpui::black().opacity(0.6));
            frame = frame.child(length.font_family(MONO).text_size(s(8.)).line_height(s(11.)).font_weight(FontWeight::BOLD).child(duration(d.seconds)));
        }
        let ago = logic::ago(SystemTime::now().duration_since(item.modified).unwrap_or_default().as_secs());
        let clip = item.clone();
        button(("clip", i), item.name.clone())
            .flex()
            .flex_none()
            .flex_col()
            .gap(s(4.))
            .rounded(s(8.))
            .hover(|s| s.bg(white(0.08)))
            .child(frame)
            .child(div().text_size(s(9.5)).line_height(s(12.)).text_color(if on { gpui::white() } else { muted() }).child(ago))
            .tooltip(tip(item.name.clone()))
            .on_click(cx.listener(move |o, _, window, cx| {
                if o.page != Page::Clips {
                    o.show(Page::Clips, window, cx);
                    o.gallery = true;
                }
                if on { o.toggle_play(window, cx) } else { o.open_clip(clip.clone(), true, window, cx) }
            }))
            .into_any_element()
    }

    fn player_controls(&self, cx: &mut Context<Self>) -> Div {
        let (playing, position) = self.current.as_ref().map_or((false, 0.), |c| (c.playing, c.position));
        let time = match self.trim {
            Some((from, to)) => format!("{} kept", duration(to - from)),
            None => format!("{} / {}", duration(position), duration(self.length())),
        };
        let bar = div().id("position").role(Role::Slider).aria_label("Position").aria_value(time.clone());
        let bar = bar.aria_numeric_value(position).aria_min_numeric_value(0.).aria_max_numeric_value(self.length());
        let play = round("play", "Play or pause (Space)", if playing { glyph::PAUSE } else { glyph::PLAY }, 24.);
        let mut buttons = div().flex().items_center().gap(s(6.)).h(s(30.));
        buttons = buttons
            .child(play.on_click(cx.listener(|o, _, window, cx| o.toggle_play(window, cx))))
            .child(round("step-back", "Back a frame (←)", glyph::BACK, 24.).on_click(cx.listener(|o, _, window, cx| o.step(false, window, cx))))
            .child(round("step", "Forward a frame (→)", glyph::FORWARD, 24.).on_click(cx.listener(|o, _, window, cx| o.step(true, window, cx))))
            .child(div().flex_1().pl(s(4.)).font_family(MONO).text_size(s(10.5)).text_color(muted()).child(time));
        if self.trim.is_some() {
            buttons = buttons
                .child(chip("confirm", "Save", glyph::CHECK).on_click(cx.listener(|o, _, window, cx| o.confirm_trim(window, cx))))
                .child(chip("cancel", "Cancel", glyph::CLOSE).on_click(cx.listener(|o, _, window, cx| o.cancel_trim(window, cx))));
        }
        let look = div().flex().flex_col().gap(s(4.)).justify_center().h(s(66.)).px(s(10.));
        look.child(bar.h(s(24.)).child(self.bar(position, cx))).child(buttons)
    }

    /// The bar under the picture, with a handle on each end of the part to keep while trimming.
    fn bar(&self, position: f64, cx: &Context<Self>) -> impl IntoElement {
        let (view, trim, (start, end), dragging) = (cx.entity(), self.trim, self.view(), self.drag.is_some());
        let marks = self.current.as_ref().map(|c| c.marks.clone()).unwrap_or_default();
        let paint = move |all: Bounds<Pixels>, _: (), window: &mut Window, _: &mut gpui::App| {
            let left = all.left() + s(HANDLE);
            let width = f32::from(all.size.width - s(HANDLE * 2.));
            let x = |t: f64| left + px(logic::x_at(t - start, width, end - start));
            let mut block = |from: Pixels, to: Pixels, height: f32, round: f32, tint: Hsla| {
                let area = Bounds::new(point(from, all.center().y - s(height) / 2.), size(to - from, s(height)));
                window.paint_quad(fill(area, tint).corner_radii(s(round)));
            };
            block(left, left + px(width), 4., 2., white(0.15));
            if trim.is_none() {
                for (from, to) in &marks {
                    let from = x(*from as f64 / 1000.);
                    // Thin ones in a long clip would be too small to see.
                    block(from, x(*to as f64 / 1000.).max(from + s(3.)), 10., 2., color(accent()).opacity(0.75));
                }
            }
            match trim {
                Some((from, to)) => {
                    block(x(from), x(to), 10., 0., color(accent()).opacity(0.75));
                    block(x(from) - s(HANDLE), x(from), 20., 3., color(accent()));
                    block(x(to), x(to) + s(HANDLE), 20., 3., color(accent()));
                }
                None => block(left, x(position), 4., 2., white(0.7)),
            }
            block(x(position) - s(1.), x(position) + s(1.), 14., 0., gpui::white());

            // Followed in the whole window, so a drag can leave the bar.
            let at = move |p: gpui::Point<Pixels>| f32::from(p.x - left);
            window.on_mouse_event({
                let view = view.clone();
                move |e: &MouseDownEvent, phase, window, cx| {
                    if phase.bubble() && e.button == MouseButton::Left && all.contains(&e.position) {
                        view.update(cx, |o, cx| o.press(at(e.position), width, e.click_count, window, cx));
                    }
                }
            });
            if dragging {
                window.on_mouse_event({
                    let view = view.clone();
                    move |e: &MouseMoveEvent, phase, window, cx| {
                        if phase.capture() {
                            view.update(cx, |o, cx| match e.pressed_button {
                                Some(MouseButton::Left) => o.drag_to(at(e.position), width, window, cx),
                                _ => o.drag = None,
                            });
                        }
                    }
                });
                window.on_mouse_event(move |_: &MouseUpEvent, phase, _, cx| {
                    if phase.capture() {
                        view.update(cx, |o, cx| {
                            o.drag = None;
                            cx.notify();
                        });
                    }
                });
            }
        };
        canvas(|_, _, _| (), paint).size_full()
    }

    /// Runs after everything else is drawn.
    fn end_of_frame(&self, started: Instant, cx: &Context<Self>) -> impl IntoElement {
        let (first, frames, asked) = (self.timing.first_drawn.clone(), self.timing.frames.clone(), cx.global::<State>().asked);
        let focus = self.focus.clone();
        let paint = move |_, _, window: &mut Window, _: &mut gpui::App| {
            if first.get().is_none() {
                first.set(Some(asked.elapsed()));
            }
            if let Some(f) = frames {
                f.borrow_mut().push((started, ms(started)));
            }
            // A click takes the keyboard off the button that Tab left it on.
            window.on_mouse_event(move |_: &MouseDownEvent, phase, window, cx| {
                if phase.capture() {
                    window.focus(&focus, cx);
                }
            });
        };
        canvas(|_, _, _| (), paint).absolute().size_0()
    }
}

impl Render for Overlay {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let started = Instant::now();
        let behind = div().id("behind").absolute().size_full().on_click(cx.listener(|_, _, window, cx| ui::close(window, cx)));
        let center = div().absolute().size_full().flex().flex_col().items_center().justify_center().gap(s(12.));
        let center = match self.page {
            Page::Clips => self.laid_out(window, cx),
            Page::News => {
                let height = f32::from(window.viewport_size().height - px(120.)).min(560.);
                center.child(self.news(height, cx))
            }
            Page::Recap => {
                let height = f32::from(window.viewport_size().height - px(120.)).min(560.);
                center.child(self.recap(height, cx))
            }
            Page::Welcome(step) => {
                let height = f32::from(window.viewport_size().height - px(120.));
                center.child(self.welcome(step, height, cx))
            }
            Page::Settings(section) => {
                let height = f32::from(window.viewport_size().height - px(120.)).min(700.);
                center.child(self.settings_sheet(section, height, cx))
            }
        };
        let message = cx.global::<State>().message.clone().map(|(text, wrong)| {
            let dot = div().flex_none().size(px(8.)).rounded_full().bg(color(if wrong { 0xFFB454 } else { accent() }));
            let look = div().id("message").role(Role::Alert).aria_label(text.clone()).flex().items_center().gap(s(8.)).max_w(px(760.));
            let look = look.px(s(14.)).py(s(8.)).rounded(s(14.)).bg(color(PANEL)).border_1().border_color(line()).text_size(s(11.));
            div().absolute().bottom(s(18.)).w_full().flex().justify_center().child(look.child(dot).child(div().min_w_0().child(text)))
        });
        div()
            .id("overlay")
            .role(Role::Application)
            .aria_label("Afterimage")
            .track_focus(&self.focus)
            .capture_key_down(cx.listener(Self::key))
            .relative()
            .size_full()
            .font_family("Segoe UI")
            .text_color(gpui::white())
            .bg(gpui::black().opacity(cx.global::<State>().settings.dim as f32 / 100.))
            .child(behind)
            .child(center)
            .children(message)
            .child(self.end_of_frame(started, cx))
            .children(self.pointer.map(arrow))
    }
}
