use crate::{
    addons_view::quiet,
    controls::*,
    logic::Choice,
    online,
    overlay::{Overlay, Page},
    settings::{Settings, Shortcut},
    settings_view::{LINE, MUTED, ROW_LINE, TEXT, Toggle, row, small},
    ui::{self, State},
};
use gpui::{AnyElement, Context, Div, FontWeight, div, prelude::*, px};
use std::sync::{
    Arc,
    atomic::{AtomicU32, Ordering::Relaxed},
};

/// The first steps, shown once.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Step {
    Importing,
    Recording,
    Replays,
    Extras,
    Shortcuts,
}

impl Step {
    pub const ALL: [Self; 5] = [Self::Importing, Self::Recording, Self::Replays, Self::Extras, Self::Shortcuts];

    fn about(self) -> (&'static str, &'static str) {
        match self {
            Self::Importing => ("Bring your settings along", "You already have a recorder set up. Afterimage can start with the same settings."),
            Self::Recording => ("What gets recorded", "The usual settings work well for most games."),
            Self::Replays => ("How far back clips go", "Instant Replay always remembers the last bit, so you can save it after something happens."),
            Self::Extras => ("Extras", "Things you can add now or later. Nothing is installed until you press the button."),
            Self::Shortcuts => ("Your shortcuts", "They work in a game. Click one to change it."),
        }
    }

    /// The steps for this PC: there's nothing to bring along without another recorder.
    pub fn list(recorders: bool) -> Vec<Self> {
        Self::ALL.into_iter().filter(|s| recorders || *s != Self::Importing).collect()
    }
}

/// What's known about newer versions.
#[derive(Clone, Debug)]
pub enum Update {
    Unknown,
    Asking,
    Newest,
    Out(online::Release),
    /// How far downloading it is in percent.
    Getting(Arc<AtomicU32>),
    Failed(String),
}

impl Overlay {
    pub fn welcome(&self, step: Step, height: f32, cx: &mut Context<Self>) -> AnyElement {
        let s = &cx.global::<State>().settings.clone();
        let steps = Step::list(!cx.global::<State>().recorders.is_empty());
        let at = steps.iter().position(|x| *x == step).unwrap_or(0);
        let (title, about) = step.about();
        let rows = match step {
            Step::Importing => self.recorders(cx),
            Step::Recording => vec![
                self.choice(Choice::Height, s, cx),
                self.choice(Choice::Rate, s, cx),
                self.choice(Choice::Quality, s, cx),
                self.switch(Toggle::System, "", s, cx),
                self.switch(Toggle::Microphone, "", s, cx),
            ],
            Step::Replays => vec![self.switch(Toggle::Replay, "Keeps the last moments ready to save", s, cx), self.choice(Choice::Length, s, cx)],
            Step::Extras => vec![self.blur_row(cx), self.switch(Toggle::Phone, "Watch, download and trim your clips on your phone", s, cx), self.phone(cx)],
            Step::Shortcuts => Shortcut::ALL.map(|k| self.shortcut(k, cx)).into(),
        };
        let dots = steps.iter().map(|x| div().size(px(6.)).rounded_full().bg(color(if *x == step { accent() } else { LINE })));
        let (back, next) = (at.checked_sub(1).map(|i| steps[i]), steps.get(at + 1).copied());
        let foot = div().flex().flex_none().items_center().gap(px(10.)).px(px(28.)).py(px(18.)).child(div().flex_1().flex().gap(px(6.)).children(dots));
        let foot = foot.when_some(back, |f, to| f.child(small("Back").on_click(cx.listener(move |o, _, window, cx| o.show(Page::Welcome(to), window, cx)))));
        let foot = match next {
            Some(to) => foot
                .child(small("Skip").on_click(cx.listener(|o, _, window, cx| o.show(Page::Clips, window, cx))))
                .child(small("Next").border_color(color(accent())).text_color(color(accent())).on_click(cx.listener(move |o, _, window, cx| o.show(Page::Welcome(to), window, cx)))),
            None => foot.child(small("Start").border_color(color(accent())).text_color(color(accent())).on_click(cx.listener(|o, _, window, cx| o.show(Page::Clips, window, cx)))),
        };
        let head = div().flex_none().flex().flex_col().gap(px(6.)).px(px(28.)).pt(px(26.)).pb(px(14.));
        let head = head
            .child(div().text_size(px(22.)).line_height(px(28.)).font_weight(FontWeight::SEMIBOLD).text_color(color(TEXT)).child(title))
            .child(div().text_size(px(13.)).line_height(px(18.)).text_color(color(MUTED)).child(about));
        let page = div().id("welcome").flex_1().min_h_0().overflow_y_scroll().px(px(28.)).children(rows);
        let sheet = div().w(px(640.)).h(px(height.min(560.))).flex().flex_col().occlude().overflow_hidden().rounded(px(10.)).border_1().border_color(color(LINE)).bg(color(0x121312));
        sheet.child(head).child(page).child(foot).into_any_element()
    }

    /// The other recorders on this PC with what they'd bring.
    fn recorders(&self, cx: &mut Context<Self>) -> Vec<Div> {
        let (found, s) = (cx.global::<State>().recorders.clone(), cx.global::<State>().settings.clone());
        let one = |r: crate::recorders::Recorder| {
            let name = r.name;
            let said = r.apply(&mut s.clone()).join(" · ");
            let button = small("Use these").on_click(cx.listener(move |_, _, _, cx| {
                let mut s = cx.global::<State>().settings.clone();
                r.apply(&mut s);
                ui::change(cx, s);
                ui::use_keys(cx);
                ui::tell(cx, format!("Took over your settings from {name}"), false);
                cx.notify();
            }));
            let words = div().flex_1().min_w_0().flex().flex_col().gap(px(3.));
            let words = words.child(div().text_size(px(14.)).text_color(color(TEXT)).child(name)).child(quiet(said));
            div().flex().items_center().gap(px(16.)).py(px(13.)).border_b_1().border_color(color(ROW_LINE)).child(words).child(button)
        };
        found.into_iter().map(one).collect()
    }

    /// What changed since the version that was here before.
    pub fn news(&self, height: f32, cx: &mut Context<Self>) -> Div {
        let news = cx.global::<State>().news.clone();
        let many = news.len() > 1;
        let title = news.first().map_or("Nothing new since the last version".into(), |n| format!("What's new in Afterimage {}", n.0));
        let mut rows = div().id("news").flex_1().min_h_0().overflow_y_scroll().flex().flex_col().gap(px(10.)).text_size(px(14.)).line_height(px(20.));
        for (version, lines) in news {
            if many {
                rows = rows.child(div().text_color(color(MUTED)).font_weight(FontWeight::SEMIBOLD).child(version));
            }
            for line in lines {
                let dot = div().flex_none().text_color(color(accent())).child("•");
                rows = rows.child(div().flex().gap(px(10.)).child(dot).child(div().flex_1().min_w_0().child(line)));
            }
        }
        let done = small("Got it").border_color(color(accent())).text_color(color(accent()));
        let done = done.on_click(cx.listener(|o, _, window, cx| o.show(Page::Clips, window, cx)));
        let look = div().w(px(560.)).max_h(px(height)).flex().flex_col().gap(px(16.)).p(px(24.)).rounded(px(10.)).occlude();
        look.border_1()
            .border_color(color(LINE))
            .bg(color(0x121312))
            .text_color(color(TEXT))
            .child(div().text_size(px(20.)).line_height(px(26.)).font_weight(FontWeight::BOLD).child(title))
            .child(rows)
            .child(div().flex().justify_end().child(done))
    }

    pub fn general(&self, s: &Settings, cx: &mut Context<Self>) -> Vec<Div> {
        let update = cx.global::<State>().update.clone();
        let line = |about: String| div().flex().items_center().gap(px(10.)).py(px(13.)).border_b_1().border_color(color(ROW_LINE)).child(quiet(about).flex_1().min_w_0());
        let check = || small("Check now").on_click(cx.listener(|_, _, _, cx| ui::look_for_updates(cx, true)));
        let update = match update {
            Update::Unknown => line(format!("This is Afterimage {}", online::VERSION)).child(check()),
            Update::Asking => line("Checking…".into()),
            Update::Newest => line("There's nothing newer".into()).child(check()),
            Update::Getting(done) => line(format!("Downloading {}%. Afterimage closes and opens again by itself", done.load(Relaxed))),
            Update::Out(new) if new.setup.is_some() && crate::update::installed() => {
                line(format!("Afterimage {} is out", new.version)).child(small("Update now").on_click(cx.listener(move |_, _, _, cx| ui::install_update(new.clone(), cx))))
            }
            Update::Out(new) => line(format!("Afterimage {} is out", new.version)).child(small("Open the download page").on_click(cx.listener(|_, _, window, cx| ui::open_releases(window, cx)))),
            Update::Failed(why) => line(why).child(check()),
        };
        let on = crate::update::starts_with_windows();
        let with_windows = row("Start with Windows", "Ready to save a clip without opening it first").border_b_1().border_color(color(ROW_LINE));
        let with_windows = with_windows.child(small(if on { "On" } else { "Off" }).on_click(cx.listener(move |_, _, _, cx| {
            if let Err(e) = crate::update::start_with_windows(!on) {
                ui::tell(cx, format!("Windows didn't allow that: {e:#}"), true);
            }
            cx.notify();
        })));
        let mut rows = vec![with_windows, self.switch(Toggle::Updates, "Looks for a new version when it starts", s, cx), update];
        let recorders = self.recorders(cx);
        if !recorders.is_empty() {
            rows.push(row("Settings from another recorder", "Found on this PC"));
            rows.extend(recorders);
        }
        rows.push(row("First steps", "Shows the welcome screen again").child(small("Show").on_click(cx.listener(|o, _, window, cx| {
            let first = Step::list(!cx.global::<State>().recorders.is_empty())[0];
            o.show(Page::Welcome(first), window, cx);
        }))));
        rows
    }
}
