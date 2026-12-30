use crate::{
    addons_view::Typing,
    controls::*,
    logic::{Choice, fits_as_segments},
    overlay::{Overlay, Page, Section},
    settings::{Key, Settings, Shortcut, Source, duration},
    system,
    ui::{self, State},
};
use gpui::{AnyElement, BoxShadow, Context, Div, FontWeight, Role, SharedString, Stateful, Toggled, div, prelude::*, px};

pub const TEXT: u32 = 0xE9E9E6;
pub const MUTED: u32 = 0x7D7E79;
pub const VALUE: u32 = 0xB5B6B1;
pub const LINE: u32 = 0x2A2B29;
pub const ROW_LINE: u32 = 0x1F201E;
const SELECTED_TEXT: u32 = 0x04140A;
/// Widest a row of segments may get before it turns into a drop-down.
const SEGMENTS: f32 = 330.;

/// A setting that's on or off.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Toggle {
    Replay,
    System,
    Microphone,
    Pointer,
    ForGood,
    Phone,
    Updates,
    Sessions,
    Keys,
    AppSounds,
    Recap,
    GameCapture,
}

impl Toggle {
    pub const ALL: [Self; 12] = [Self::Sessions, Self::Keys, Self::AppSounds, Self::Recap, Self::GameCapture, Self::Replay, Self::System, Self::Microphone, Self::Pointer, Self::ForGood, Self::Phone, Self::Updates];

    fn title(self) -> &'static str {
        match self {
            Self::Replay => "Instant Replay",
            Self::Sessions => "Keep whole sessions",
            Self::Keys => "Remember key presses",
            Self::AppSounds => "Each app on its own track",
            Self::Recap => "Ask when a game closes",
            Self::GameCapture => "Game capture with OBS",
            Self::System => "Record system audio",
            Self::Microphone => "Record microphone",
            Self::Pointer => "Record the mouse pointer",
            Self::ForGood => "Skip the Recycle Bin",
            Self::Phone => "Phone access",
            Self::Updates => "Check for updates",
        }
    }

    pub fn on(self, s: &Settings) -> bool {
        match self {
            Self::Replay => s.replay_on,
            Self::Sessions => s.sessions,
            Self::Keys => s.keys_held,
            Self::AppSounds => s.app_sounds,
            Self::Recap => s.recap,
            Self::GameCapture => s.game_capture,
            Self::System => s.system_sound,
            Self::Microphone => s.microphone,
            Self::Pointer => s.pointer,
            Self::ForGood => s.delete_for_good,
            Self::Phone => s.phone,
            Self::Updates => s.check_updates,
        }
    }
}

/// A small button with a frame.
pub fn small(name: impl Into<SharedString>) -> Stateful<Div> {
    let name = name.into();
    let b = button(name.clone(), name.clone()).flex_none().px(px(10.)).py(px(5.)).rounded(px(4.)).border_color(color(LINE)).hover(|s| s.bg(white(0.04)));
    b.text_size(px(12.)).line_height(px(15.)).text_color(color(VALUE)).child(name)
}

pub fn row(title: impl Into<SharedString>, hint: impl Into<SharedString>) -> Div {
    let (title, hint) = (title.into(), hint.into());
    let mut label = div().flex_1().min_w_0().flex().flex_col().gap(px(3.));
    label = label.child(div().text_size(px(14.)).line_height(px(18.)).text_color(color(TEXT)).child(title));
    if !hint.is_empty() {
        label = label.child(div().text_size(px(12.)).line_height(px(16.)).text_color(color(MUTED)).child(hint));
    }
    div().flex().items_center().gap(px(16.)).py(px(13.)).child(label)
}

fn hint(choice: Choice) -> &'static str {
    match choice {
        Choice::Codec => "H.264 plays everywhere. HEVC and AV1 make smaller files, but need a graphics card and a player that know them",
        Choice::Quality => "How much room the video gets: more looks better and makes larger files",
        Choice::Bitrate => "How much the video gets each second. More looks better and makes larger files",
        Choice::Effort => "Fastest leaves the graphics card more room for the game, for a slightly worse picture",
        Choice::Keep => "Favorites and clips you renamed always stay",
        Choice::Layout => "Classic and Text start small and show your clips when you ask for them",
        Choice::Length => "Save replay keeps this much of what just happened",
        _ => "",
    }
}

/// Everything there is to capture now.
fn all_sources() -> Vec<Source> {
    let screens = system::screens().into_iter().map(|s| Source::Screen(s.1));
    let mut apps = system::apps();
    apps.sort_by_key(|a| a.name.to_lowercase());
    let apps = apps.into_iter().map(|a| Source::App { key: a.key, name: a.name });
    [Source::Active].into_iter().chain(screens).chain(apps).collect()
}

impl Overlay {
    /// Waits for the new key of a shortcut, or stops waiting.
    pub fn choose(&mut self, shortcut: Option<Shortcut>, cx: &mut Context<Self>) {
        self.choosing = shortcut;
        ui::listen(cx, shortcut.is_none());
        cx.notify();
    }

    /// Esc keeps the key it had, Backspace and Delete take it away.
    pub fn chose(&mut self, key: Key, cx: &mut Context<Self>) {
        match (self.choosing, key) {
            (Some(_), Key { code: 0x1B, modifiers: 0 }) => self.choose(None, cx),
            (Some(shortcut), key) => {
                self.choosing = None;
                let key = if matches!(key, Key { code: 0x08 | 0x2E, modifiers: 0 }) { Key::default() } else { key };
                ui::set_key(cx, shortcut, key);
                cx.notify();
            }
            _ => {}
        }
    }

    fn backup(&self, s: &Settings, cx: &mut Context<Self>) -> Div {
        let to = s.backup.as_ref().map(|f| format!("Copied to {}", f.display()));
        let hint = to.unwrap_or("Copies them to another drive or an online folder".into());
        row("Back up favorites", hint)
            .child(small("Choose a folder").on_click(cx.listener(|_, _, window, cx| {
                ui::ask_for(true, window, cx, |folder, cx| {
                    let s = cx.global::<State>().settings.clone();
                    ui::change(cx, Settings { backup: Some(folder), ..s });
                });
            })))
            .when(s.backup.is_some(), |r| {
                r.child(small("Turn off").on_click(cx.listener(|_, _, _, cx| {
                    let s = cx.global::<State>().settings.clone();
                    ui::change(cx, Settings { backup: None, ..s });
                    cx.notify();
                })))
            })
    }

    pub fn shortcut(&self, shortcut: Shortcut, cx: &mut Context<Self>) -> Div {
        let state = cx.global::<State>();
        let (waiting, taken) = (self.choosing == Some(shortcut), state.taken.contains(&shortcut));
        let text = if waiting { "Press the keys…".into() } else { state.settings.key(shortcut).name() };
        let hint = if waiting {
            "Esc keeps the old one, Backspace removes it"
        } else if taken {
            "Another app uses this one, so it does nothing here"
        } else {
            ""
        };
        let key = button(shortcut.title(), SharedString::from(format!("{}: {text}", shortcut.title())))
            .flex_none()
            .px(px(10.))
            .py(px(5.))
            .rounded(px(4.))
            .border_color(color(if waiting { accent() } else { LINE }))
            .hover(|s| s.bg(white(0.04)))
            .font_family(MONO)
            .text_size(px(12.))
            .line_height(px(15.))
            .text_color(color(if taken { RECORD } else { VALUE }))
            .child(text)
            .on_click(cx.listener(move |o, _, _, cx| o.choose((!waiting).then_some(shortcut), cx)));
        row(shortcut.title(), hint).border_b_1().border_color(color(ROW_LINE)).child(key)
    }

    pub fn flip(&mut self, toggle: Toggle, cx: &mut Context<Self>) {
        let mut s = cx.global::<State>().settings.clone();
        match toggle {
            Toggle::Replay => return ui::replay(cx, !self.status.replay_on),
            Toggle::Sessions => s.sessions = !s.sessions,
            Toggle::Keys => s.keys_held = !s.keys_held,
            Toggle::AppSounds => s.app_sounds = !s.app_sounds,
            Toggle::Recap => s.recap = !s.recap,
            Toggle::GameCapture => s.game_capture = !s.game_capture,
            Toggle::System => s.system_sound = !s.system_sound,
            Toggle::Microphone => s.microphone = !s.microphone,
            Toggle::Pointer => s.pointer = !s.pointer,
            Toggle::ForGood => s.delete_for_good = !s.delete_for_good,
            Toggle::Phone => s.phone = !s.phone,
            Toggle::Updates => s.check_updates = !s.check_updates,
        }
        ui::change(cx, s);
    }

    pub fn pick(&mut self, choice: Choice, i: usize, cx: &mut Context<Self>) {
        self.list = None;
        let mut s = cx.global::<State>().settings.clone();
        choice.pick(&mut s, i);
        ui::change(cx, s);
        cx.notify();
    }

    pub fn open_list(&mut self, choice: Choice, cx: &mut Context<Self>) {
        let at = choice.picked(&cx.global::<State>().settings).unwrap_or(0);
        self.list = if self.list.is_some_and(|l| l.0 == choice) { None } else { Some((choice, at)) };
        cx.notify();
    }

    pub fn choice(&self, choice: Choice, s: &Settings, cx: &mut Context<Self>) -> Div {
        let (labels, picked) = (choice.labels(), choice.picked(s));
        let row = row(choice.title(), hint(choice));
        let all = div().border_b_1().border_color(color(ROW_LINE));
        if fits_as_segments(labels, SEGMENTS) {
            let segments = labels.iter().enumerate().map(|(i, label)| {
                let on = picked == Some(i);
                let b = button((choice.title(), i), SharedString::from(format!("{}: {label}", choice.title())));
                let b = b.aria_toggled(if on { Toggled::True } else { Toggled::False }).px(px(10.)).py(px(5.)).line_height(px(15.));
                let b = if on {
                    b.bg(color(accent())).text_color(color(SELECTED_TEXT)).font_weight(FontWeight::BOLD)
                } else {
                    b.text_color(color(VALUE)).hover(|s| s.bg(white(0.04)))
                };
                let b = b.child(*label).on_click(cx.listener(move |o, _, _, cx| o.pick(choice, i, cx)));
                div().when(i > 0, |d| d.border_l_1().border_color(color(LINE))).child(b)
            });
            let segments = div().flex().flex_none().overflow_hidden().rounded(px(4.)).border_1().border_color(color(LINE)).children(segments);
            return all.child(row.child(segments.font_family(MONO).text_size(px(12.))));
        }
        let open = self.list.filter(|l| l.0 == choice).map(|l| l.1);
        let current = picked.map_or("—", |i| labels[i]);
        let closed = button(choice.title(), choice.title())
            .role(Role::ComboBox)
            .aria_expanded(open.is_some())
            // The keyboard stays on this button while the list is open, so it says which row it's at.
            .aria_value(open.map_or(current, |i| labels[i]))
            .flex()
            .flex_none()
            .items_center()
            .gap(px(8.))
            .max_w(px(240.))
            .px(px(10.))
            .py(px(5.))
            .rounded(px(4.))
            .border_color(color(LINE))
            .hover(|s| s.bg(white(0.04)))
            .child(div().truncate().font_family(MONO).text_size(px(12.)).line_height(px(15.)).text_color(color(VALUE)).child(current))
            .child(icon(if open.is_some() { glyph::UP } else { glyph::DOWN }, px(9.)).text_color(color(MUTED)))
            .on_click(cx.listener(move |o, _, _, cx| o.open_list(choice, cx)));
        let all = all.child(row.child(closed));
        let Some(at) = open else { return all };
        let options = labels.iter().enumerate().map(|(i, label)| {
            let on = picked == Some(i);
            let option = div().id((choice.title(), i)).role(Role::ListBoxOption).aria_label(*label).aria_selected(on);
            let option = option.flex().items_center().justify_between().px(px(12.)).py(px(8.)).cursor_pointer();
            option
                .when(i > 0, |d| d.border_t_1().border_color(color(ROW_LINE)))
                .when(i == at, |d| d.bg(white(0.08)))
                .hover(|s| s.bg(white(0.04)))
                .text_size(px(13.))
                .line_height(px(16.))
                .text_color(color(if on { TEXT } else { VALUE }))
                .child(*label)
                .when(on, |d| d.child(icon(glyph::CHECK, px(11.)).text_color(color(accent()))))
                .on_click(cx.listener(move |o, _, _, cx| o.pick(choice, i, cx)))
        });
        let list = div().id("list").role(Role::ListBox).aria_label(choice.title()).mb(px(13.)).overflow_hidden();
        all.child(list.rounded(px(4.)).border_1().border_color(color(LINE)).children(options))
    }

    pub fn switch(&self, toggle: Toggle, hint: &'static str, s: &Settings, cx: &mut Context<Self>) -> Div {
        let on = if toggle == Toggle::Replay { self.status.replay_on } else { toggle.on(s) };
        let knob = div().size(px(14.)).rounded_full().bg(color(if on { SELECTED_TEXT } else { MUTED }));
        let switch = button(toggle.title(), toggle.title())
            .role(Role::Switch)
            .aria_toggled(if on { Toggled::True } else { Toggled::False })
            .flex()
            .flex_none()
            .items_center()
            .when(on, |d| d.justify_end())
            .w(px(36.))
            .h(px(20.))
            .px(px(2.))
            .rounded_full()
            .bg(color(if on { accent() } else { LINE }))
            .child(knob)
            .on_click(cx.listener(move |o, _, _, cx| o.flip(toggle, cx)));
        row(toggle.title(), hint).border_b_1().border_color(color(ROW_LINE)).child(switch)
    }

    /// The phone page's address, or why there's none.
    pub fn phone(&self, cx: &mut Context<Self>) -> Div {
        let quiet = |text: String| div().text_size(px(12.)).line_height(px(17.)).text_color(color(MUTED)).child(text);
        let (address, code) = match &cx.global::<State>().phone {
            None => return div(),
            Some(Err(why)) => return div().py(px(13.)).child(quiet(why.clone()).text_color(color(RECORD))),
            Some(Ok((server, code))) => (server.address.clone(), code.clone()),
        };
        let copied = address.clone();
        let copy = small("Copy address").on_click(cx.listener(move |_, _, _, cx| {
            cx.write_to_clipboard(gpui::ClipboardItem::new_string(copied.clone()));
            ui::tell(cx, "Address copied".into(), false);
        }));
        let new = small("New address").on_click(cx.listener(|_, _, _, cx| {
            ui::new_phone_address(cx);
            cx.notify();
        }));
        let text = div().flex_1().min_w_0().flex().flex_col().gap(px(10.));
        let text = text
            .child(quiet("Scan this with your phone's camera while it's on the same Wi-Fi. If Windows asks about the firewall, allow it.".into()))
            .child(quiet(address).font_family(MONO).text_color(color(VALUE)))
            .child(quiet("Anyone on your Wi-Fi with this address can see your clips. A new address locks out phones that have the old one.".into()))
            .child(div().flex().gap(px(8.)).child(copy).child(new));
        div().flex().gap(px(18.)).py(px(16.)).child(gpui::img(code).flex_none().size(px(164.)).rounded(px(6.))).child(text)
    }

    /// What's captured: the screen in front, a certain one, or one app.
    fn source(&self, s: &Settings, cx: &mut Context<Self>) -> Div {
        let name = |source: &Source| match source {
            Source::Active => "The screen I'm using".to_string(),
            Source::Screen(id) => system::screens().into_iter().find(|s| s.1 == *id).map_or("A screen that's unplugged".into(), |s| s.2),
            Source::App { name, .. } => name.clone(),
        };
        let open = small(name(&s.source)).aria_label("What to capture").max_w(px(240.)).truncate().on_click(cx.listener(|o, _, _, cx| {
            o.sources = if o.sources.is_empty() { all_sources() } else { Vec::new() };
            cx.notify();
        }));
        let hint = if matches!(s.source, Source::App { .. }) { "Only this app's window. The whole screen while it isn't open" } else { "A screen, or just one app" };
        let all = div().border_b_1().border_color(color(ROW_LINE)).child(row("Capture", hint).child(open));
        if self.sources.is_empty() {
            return all;
        }
        let options = self.sources.iter().enumerate().map(|(i, source)| {
            let (on, label) = (*source == s.source, name(source));
            let picked = source.clone();
            button(("source", i), SharedString::from(label.clone()))
                .px(px(12.))
                .py(px(8.))
                .hover(|s| s.bg(white(0.04)))
                .text_size(px(13.))
                .line_height(px(16.))
                .text_color(color(if on { accent() } else { VALUE }))
                .child(label)
                .on_click(cx.listener(move |o, _, _, cx| {
                    o.sources = Vec::new();
                    let s = Settings { source: picked.clone(), ..cx.global::<State>().settings.clone() };
                    ui::change(cx, s);
                    cx.notify();
                }))
        });
        all.child(div().mb(px(13.)).flex().flex_col().rounded(px(4.)).border_1().border_color(color(LINE)).children(options))
    }

    /// The games with video settings of their own, and a button for the one behind the overlay.
    fn games(&self, s: &Settings, cx: &mut Context<Self>) -> Vec<Div> {
        let mut rows = Vec::new();
        if let Some(app) = system::app_of(cx.global::<State>().before) {
            let label = if s.games.contains_key(&app.key) { "Replace" } else { "Keep" };
            let title = format!("Keep these for {}", app.name);
            let keep = small(label).on_click(cx.listener(move |_, _, _, cx| {
                let mut s = cx.global::<State>().settings.clone();
                s.keep_for(app.key.clone(), app.name.clone());
                ui::change(cx, s);
                cx.notify();
            }));
            rows.push(row(title, "Uses the resolution, frame rate, quality and bitrate above whenever this game is open").border_b_1().border_color(color(ROW_LINE)).child(keep));
        }
        for (key, g) in &s.games {
            let size = if g.max_height == 0 { "screen's own size".into() } else { format!("{}p", g.max_height) };
            let rate = if g.bitrate == 0 { format!("{:?} quality", g.quality) } else { format!("{} Mbps", g.bitrate) };
            let key = key.clone();
            let remove = small("Remove").on_click(cx.listener(move |_, _, _, cx| {
                let mut s = cx.global::<State>().settings.clone();
                s.games.remove(&key);
                ui::change(cx, s);
                cx.notify();
            }));
            rows.push(row(g.name.clone(), format!("{size}, {} fps, {rate}", g.fps)).border_b_1().border_color(color(ROW_LINE)).child(remove));
        }
        rows
    }

    fn tile(&self, title: &'static str, value: String, on: bool) -> Stateful<Div> {
        let value = div().font_family(MONO).text_size(px(18.)).line_height(px(22.)).font_weight(FontWeight::SEMIBOLD).child(value);
        button(SharedString::from(format!("quick {title}")), title)
            .flex_1()
            .flex()
            .flex_col()
            .gap(px(6.))
            .px(px(14.))
            .py(px(12.))
            .rounded(px(8.))
            .bg(white(0.045))
            .hover(|s| s.bg(white(0.07)))
            .border_color(color(if on { accent() } else { LINE }))
            .child(div().text_size(px(12.)).line_height(px(15.)).text_color(color(MUTED)).child(title))
            .child(value.text_color(color(if on { accent() } else { TEXT })))
    }

    pub fn settings_sheet(&self, section: Section, height: f32, cx: &mut Context<Self>) -> AnyElement {
        let s = &cx.global::<State>().settings.clone();
        let word = |on: bool| if on { "On" } else { "Off" }.to_string();
        let hr = || div().h(px(1.)).flex_none().bg(color(LINE));
        let back = button("back", "Back to the overlay").text_size(px(13.)).text_color(color(MUTED)).child("← Back");
        let close = button("close", "Close").p(px(4.)).child(icon(glyph::CLOSE, px(11.)).text_color(color(MUTED)));
        let title = div().flex_1().text_size(px(17.)).font_weight(FontWeight::SEMIBOLD).text_color(color(TEXT)).child("Settings");
        let head = div().flex().flex_none().items_center().gap(px(16.)).px(px(24.)).h(px(58.));
        let head = head
            .child(back.on_click(cx.listener(|o, _, window, cx| o.show(Page::Clips, window, cx))))
            .child(title)
            .child(close.tooltip(tip("Close")).on_click(cx.listener(|_, _, window, cx| ui::close(window, cx))));
        let replay = if self.status.replay_on { duration(s.replay_seconds as f64) } else { "Off".into() };
        let quick = div()
            .flex()
            .flex_none()
            .gap(px(10.))
            .px(px(24.))
            .py(px(18.))
            .child(self.tile("Instant Replay", replay, self.status.replay_on).on_click(cx.listener(|o, _, _, cx| o.flip(Toggle::Replay, cx))))
            .child(
                self.tile("Frame rate", s.fps.to_string(), false)
                    .on_click(cx.listener(|o, _, window, cx| o.show(Page::Settings(Section::Video), window, cx))),
            )
            .child(
                self.tile("System audio", word(s.system_sound), s.system_sound)
                    .on_click(cx.listener(|o, _, _, cx| o.flip(Toggle::System, cx))),
            )
            .child(
                self.tile("Microphone", word(s.microphone), s.microphone)
                    .on_click(cx.listener(|o, _, _, cx| o.flip(Toggle::Microphone, cx))),
            );
        let sections = Section::ALL.map(|item| {
            let on = item == section;
            button(item.title(), item.title())
                .px(px(23.))
                .py(px(8.))
                .text_size(px(14.))
                .line_height(px(18.))
                .text_color(if on { gpui::white() } else { color(VALUE) })
                .when(on, |d| d.bg(white(0.05)))
                .hover(|s| s.bg(white(0.04)))
                .child(item.title())
                .on_click(cx.listener(move |o, _, window, cx| o.show(Page::Settings(item), window, cx)))
        });
        let rows: Vec<Div> = match section {
            Section::Video => [
                vec![self.source(s, cx)],
                vec![
                self.choice(Choice::Height, s, cx),
                self.choice(Choice::Rate, s, cx),
                self.choice(Choice::Codec, s, cx),
                self.choice(Choice::Quality, s, cx),
                self.choice(Choice::Bitrate, s, cx),
                self.choice(Choice::Effort, s, cx),
                self.switch(Toggle::Pointer, "", s, cx),
                self.switch(
                    Toggle::GameCapture,
                    if s.game_capture || crate::obs::folder().is_some() {
                        "Records a full-screen game by itself until it closes, also while you're in another window. Loads OBS Studio's hook into the game, but never into ones with anti-cheat"
                    } else {
                        "Needs OBS Studio, which isn't installed. Get it from obsproject.com"
                    },
                    s,
                    cx,
                ),
                self.switch(Toggle::Keys, "Only WASD, QERF, Shift, Ctrl, Space and the mouse buttons, and only while a game fills the screen. You can then show them on a clip you save", s, cx),
                ],
                self.games(s, cx),
            ]
            .into_iter()
            .flatten()
            .collect(),
            Section::Audio => vec![self.switch(Toggle::System, "", s, cx), self.switch(Toggle::Microphone, "", s, cx),
                self.switch(Toggle::AppSounds, "Besides the usual sound. Clips play as before, and you can then save one with only the game or without your music", s, cx)],
            Section::Replay => vec![
                self.switch(Toggle::Replay, "Keeps the last moments ready to save", s, cx),
                self.choice(Choice::Length, s, cx),
                self.switch(Toggle::Sessions, "Everything on screen goes to your drive, messages and passwords included, until you turn Instant Replay off. Saving a replay then adds a bookmark", s, cx),
            ],
            Section::Storage => vec![
                self.switch(Toggle::Recap, "Shows what you saved in it, to keep or delete", s, cx),
                self.choice(Choice::Keep, s, cx),
                self.switch(Toggle::ForGood, "Old clips are deleted for good and can't be brought back", s, cx),
                self.backup(s, cx),
                row("Convert an MKV to MP4", "Keeps the picture and sound as they are, so it only takes a moment")
                    .child(small("Choose a file").on_click(cx.listener(|_, _, window, cx| ui::ask_for(false, window, cx, ui::convert_mkv)))),
            ],
            Section::Look => {
                let typed = self.field(Typing::Accent);
                let own = row("Your own colour", if typed.is_some() { "Enter keeps it, Esc doesn't" } else { "Six letters and digits, as image editors and websites write them" });
                vec![
                    self.choice(Choice::Layout, s, cx),
                    self.choice(Choice::Accent, s, cx),
                    match typed {
                        Some(field) => own.child(field),
                        None => own
                            .child(div().flex_none().size(px(16.)).rounded_full().bg(color(s.accent)))
                            .child(small(format!("#{:06X}", s.accent)).on_click(cx.listener(|o, _, window, cx| o.start_typing(Typing::Accent, window, cx)))),
                    },
                    self.choice(Choice::Dim, s, cx),
                ]
            }
            Section::Phone => vec![self.switch(Toggle::Phone, "Watch, download and trim your clips on your phone", s, cx), self.phone(cx)],
            Section::General => self.general(s, cx),
            Section::Addons => self.addons(s, cx),
            Section::Shortcuts => Shortcut::ALL.map(|k| self.shortcut(k, cx)).into(),
        };
        let page = div().id("page").flex_1().min_w_0().h_full().overflow_y_scroll().px(px(24.)).py(px(6.)).children(rows);
        let nav = div().flex_none().w(px(180.)).h_full().py(px(10.)).border_r_1().border_color(color(LINE)).children(sections);
        div()
            .w(px(800.))
            .h(px(height))
            .flex()
            .flex_col()
            .occlude()
            .overflow_hidden()
            .rounded(px(10.))
            .border_1()
            .border_color(color(LINE))
            .bg(color(0x121312))
            .shadow(vec![BoxShadow::new(px(0.), px(20.), gpui::black().opacity(0.6)).blur_radius(px(40.))])
            .child(head)
            .child(hr())
            .child(quick)
            .child(hr())
            .child(div().flex_1().min_h_0().flex().child(nav).child(page))
            .into_any_element()
    }
}
