use crate::{
    blur::{GROUPS, Kind, Preset, Setting},
    controls::*,
    online,
    overlay::Overlay,
    settings::Settings,
    settings_view::{MUTED, ROW_LINE, TEXT, VALUE, row, small},
    system,
    ui::{self, State},
};
use anyhow::{Context as _, ensure};
use gpui::{Context, Div, KeyDownEvent, SharedString, Window, div, prelude::*, px};
use std::sync::{
    Arc,
    atomic::{AtomicBool, AtomicU32, Ordering::Relaxed},
};

/// What's being typed.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Typing {
    /// The name of a new preset, which starts as a copy of the open one.
    New,
    Rename,
    Value(&'static str),
    /// The open clip's new name.
    Clip,
    /// The overlay's own colour.
    Accent,
}

/// f0e blur on this PC.
pub struct Blur {
    pub installed: bool,
    /// How far installing is in percent, and what stops it.
    pub installing: Option<(Arc<AtomicU32>, Arc<AtomicBool>)>,
    pub newer: Option<String>,
}

pub fn quiet(text: impl Into<SharedString>) -> Div {
    div().text_size(px(12.)).line_height(px(17.)).text_color(color(MUTED)).child(text.into())
}

impl Overlay {
    pub fn install_blur(&mut self, cx: &mut Context<Self>) {
        let blur = &mut cx.global_mut::<State>().blur;
        if blur.installing.is_some() {
            return;
        }
        let (done, stop) = (Arc::new(AtomicU32::new(0)), Arc::new(AtomicBool::new(false)));
        blur.installing = Some((done.clone(), stop.clone()));
        let stopped = stop.clone();
        let (send, made) = async_channel::bounded(1);
        std::thread::spawn(move || {
            let _ = send.send_blocking(online::install_blur(|p| done.store((p * 100.) as u32, Relaxed), &stop));
        });
        // It goes on when the overlay closes.
        cx.spawn(async move |_, cx| {
            let Ok(made) = made.recv().await else { return };
            cx.update(|cx| {
                let blur = &mut cx.global_mut::<State>().blur;
                blur.installing = None;
                blur.installed = system::blur().is_some();
                match made {
                    Ok(version) => {
                        cx.global_mut::<State>().blur.newer = None;
                        ui::change(cx, Settings { blur_version: version, ..cx.global::<State>().settings.clone() });
                        ui::tell(cx, "f0e blur is installed. Pick a preset when you trim a clip".into(), false);
                    }
                    Err(_) if stopped.load(Relaxed) => ui::tell(cx, "Stopped, nothing was installed".into(), false),
                    Err(e) => ui::tell(cx, format!("Couldn't install f0e blur: {e:#}"), true),
                }
                cx.refresh_windows();
            });
        })
        .detach();
        cx.notify();
    }

    /// Changes the open preset.
    fn edit(&mut self, cx: &mut Context<Self>, change: impl FnOnce(&mut Preset)) {
        let mut s = cx.global::<State>().settings.clone();
        if let Some(p) = s.blur_presets.get_mut(self.preset) {
            change(p);
            ui::change(cx, s);
            cx.notify();
        }
    }

    pub fn start_typing(&mut self, what: Typing, window: &mut Window, cx: &mut Context<Self>) {
        // The button that was pressed goes away, and the keys with it.
        window.focus(&self.focus, cx);
        let preset = cx.global::<State>().settings.blur_presets.get(self.preset);
        let text = match what {
            Typing::New => String::new(),
            Typing::Accent => format!("{:06X}", cx.global::<State>().settings.accent),
            Typing::Clip => self.current.as_ref().map(|c| c.item.name.clone()).unwrap_or_default(),
            Typing::Rename => preset.map(|p| p.name.clone()).unwrap_or_default(),
            Typing::Value(key) => preset.map(|p| p.get(key).to_string()).unwrap_or_default(),
        };
        self.typing = Some((what, text));
        cx.notify();
    }

    /// Keeps what was typed. Stays open when it can't be used.
    pub fn finish_typing(&mut self, cx: &mut Context<Self>) {
        let Some((what, text)) = self.typing.clone() else { return };
        let done = self.use_text(what, text.trim(), cx);
        match done {
            Ok(()) => self.typing = None,
            Err(e) => ui::tell(cx, format!("{e:#}"), true),
        }
        cx.notify();
    }

    fn use_text(&mut self, what: Typing, text: &str, cx: &mut Context<Self>) -> anyhow::Result<()> {
        let mut s = cx.global::<State>().settings.clone();
        if what == Typing::Accent {
            s.accent = crate::logic::parse_color(text).context("Type six letters or digits, like 3CC4B4")?;
        } else if let Typing::Value(key) = what {
            let preset = s.blur_presets.get_mut(self.preset);
            ensure!(preset.is_some_and(|p| p.set(key, text)), "That value doesn't work here");
        } else {
            ensure!(!text.is_empty(), "Type a name first");
            let taken = s.blur_presets.iter().enumerate().any(|(i, p)| p.name.eq_ignore_ascii_case(text) && (what == Typing::New || i != self.preset));
            ensure!(!taken, "There's a preset with that name already");
            if what == Typing::New {
                let from = s.blur_presets.get(self.preset).cloned().or_else(|| Preset::usual().into_iter().next());
                s.blur_presets.extend(from.map(|p| p.named(text)));
                self.preset = s.blur_presets.len() - 1;
            } else if let Some(p) = s.blur_presets.get_mut(self.preset) {
                p.name = text.into();
            }
        }
        ui::change(cx, s);
        Ok(())
    }

    pub fn delete_preset(&mut self, cx: &mut Context<Self>) {
        let mut s = cx.global::<State>().settings.clone();
        if self.preset < s.blur_presets.len() {
            let gone = s.blur_presets.remove(self.preset);
            self.export.blur = self.export.blur.take().filter(|p| p.name != gone.name);
            self.preset = self.preset.min(s.blur_presets.len().saturating_sub(1));
            ui::change(cx, s);
        }
        self.typing = None;
        cx.notify();
    }

    /// Adds what f0e's own blur app is set to as a preset.
    fn read_own(&mut self, cx: &mut Context<Self>) {
        let file = std::env::var_os("APPDATA").map(|a| std::path::Path::new(&a).join("blur").join(".blur-config.cfg"));
        let Some(own) = file.and_then(|f| std::fs::read_to_string(f).ok()).and_then(|t| Preset::read(&t, "My f0e blur")) else {
            return ui::tell(cx, "f0e's blur app has no settings of its own on this PC".into(), true);
        };
        let mut s = cx.global::<State>().settings.clone();
        s.blur_presets.retain(|p| p.name != own.name);
        s.blur_presets.push(own);
        self.preset = s.blur_presets.len() - 1;
        ui::change(cx, s);
        cx.notify();
    }

    /// True when the key belonged to the text being typed.
    pub fn typed(&mut self, e: &KeyDownEvent, cx: &mut Context<Self>) -> bool {
        let Some((_, text)) = &mut self.typing else { return false };
        let k = &e.keystroke;
        match k.key.as_str() {
            "escape" => self.typing = None,
            "enter" => self.finish_typing(cx),
            "backspace" => {
                text.pop();
            }
            "v" if k.modifiers.control && !k.modifiers.alt => {
                let pasted = cx.read_from_clipboard().and_then(|c| c.text()).unwrap_or_default();
                text.extend(pasted.chars().filter(|c| !c.is_control()).take(2000));
            }
            // Alt Gr is Ctrl and Alt together and makes characters too.
            _ if k.modifiers.control != k.modifiers.alt => {}
            _ => text.extend(k.key_char.iter().flat_map(|c| c.chars()).filter(|c| !c.is_control())),
        }
        cx.notify();
        true
    }

    /// The text being typed in its box, or None while it isn't this one.
    pub fn field(&self, what: Typing) -> Option<Div> {
        let (_, text) = self.typing.as_ref().filter(|t| t.0 == what)?;
        let field = div().flex().items_center().min_w(px(120.)).max_w(px(300.)).px(px(8.)).py(px(4.)).rounded(px(4.)).border_1().border_color(color(accent()));
        let field = field.font_family(MONO).text_size(px(12.)).line_height(px(17.)).text_color(color(TEXT)).overflow_hidden();
        Some(field.child(text.clone()).child(div().flex_none().w(px(1.)).h(px(13.)).bg(color(accent()))))
    }

    /// Whether f0e blur is here, and the button that gets it.
    pub fn blur_row(&self, cx: &mut Context<Self>) -> Div {
        let blur = &cx.global::<State>().blur;
        let (installed, newer) = (blur.installed, blur.newer.clone());
        let about = if installed { "Adds motion blur to a part of a clip when you trim it" } else { "Motion blur for your clips. A free program of its own by f0e, 180 MB to download" };
        let head = row("f0e blur", about).border_b_1().border_color(color(ROW_LINE));
        match (&blur.installing, installed, newer) {
            (Some((done, stop)), ..) => {
                let (done, stop) = (done.load(Relaxed), stop.clone());
                let text = if done >= 96 { "Installing…".to_string() } else { format!("Downloading {done}%") };
                let head = head.child(quiet(text));
                if done >= 96 { head } else { head.child(small("Stop").on_click(move |_, _, _| stop.store(true, Relaxed))) }
            }
            (None, true, None) => head.child(quiet("Installed")),
            (None, true, Some(version)) => head.child(quiet(format!("{version} is out"))).child(small("Update").on_click(cx.listener(|o, _, _, cx| o.install_blur(cx)))),
            (None, false, _) => head.child(small("Install").on_click(cx.listener(|o, _, _, cx| o.install_blur(cx)))),
        }
    }

    pub fn addons(&self, s: &Settings, cx: &mut Context<Self>) -> Vec<Div> {
        let head = self.blur_row(cx);
        let extra = quiet("GIF and MP3 need no add-on here: they're in Save as when you trim a clip.").py(px(13.));
        if !cx.global::<State>().blur.installed {
            return vec![head, extra];
        }
        let presets = s.blur_presets.iter().enumerate().map(|(i, p)| {
            let on = i == self.preset;
            small(SharedString::from(p.name.clone())).when(on, |b| b.border_color(color(accent())).text_color(color(accent()))).on_click(cx.listener(move |o, _, _, cx| {
                (o.preset, o.typing) = (i, None);
                cx.notify();
            }))
        });
        let presets = div().flex().flex_wrap().gap(px(6.)).pt(px(14.)).pb(px(8.)).children(presets);
        let buttons = div().flex().flex_wrap().items_center().gap(px(6.)).pb(px(12.));
        let naming = self.field(Typing::New).map(|f| ("New preset's name", f)).or_else(|| self.field(Typing::Rename).map(|f| ("Rename to", f)));
        let buttons = match naming {
            Some((title, field)) => buttons.child(quiet(title)).child(field).child(quiet("Enter keeps it, Esc doesn't")),
            None => buttons
                .child(small("New preset").on_click(cx.listener(|o, _, window, cx| o.start_typing(Typing::New, window, cx))))
                .when(!s.blur_presets.is_empty(), |b| {
                    b.child(small("Rename").on_click(cx.listener(|o, _, window, cx| o.start_typing(Typing::Rename, window, cx))))
                        .child(small("Blur many clips…").on_click(cx.listener(|o, _, window, cx| {
                            if let Some(preset) = cx.global::<State>().settings.blur_presets.get(o.preset).cloned() {
                                ui::ask_for_files(false, true, window, cx, |files, cx| ui::blur_clips(files, preset, cx));
                            }
                        })))
                        .child(small("Delete preset").on_click(cx.listener(|o, _, _, cx| o.delete_preset(cx))))
                })
                .child(small("Copy f0e blur's settings").on_click(cx.listener(|o, _, _, cx| o.read_own(cx)))),
        };
        let mut rows = vec![head, presets, buttons];
        if let Some(p) = s.blur_presets.get(self.preset) {
            for (title, settings) in GROUPS {
                if !title.is_empty() {
                    rows.push(div().pt(px(14.)).pb(px(4.)).text_size(px(12.)).text_color(color(accent())).child(title));
                }
                rows.extend(settings.iter().filter(|s| p.shows(s)).map(|setting| self.blur_setting(setting, p, cx)));
            }
        }
        rows.push(extra);
        rows
    }

    fn blur_setting(&self, setting: &'static Setting, p: &Preset, cx: &mut Context<Self>) -> Div {
        let row = row(setting.title, setting.hint).py(px(8.)).border_b_1().border_color(color(ROW_LINE));
        if let Some(field) = self.field(Typing::Value(setting.key)) {
            return row.child(field);
        }
        let now = p.get(setting.key).to_string();
        let press = |up: bool| {
            let (id, sign) = if up { ("more", "+") } else { ("less", "−") };
            let b = button((setting.key, up as usize), SharedString::from(format!("{} {id}", setting.title))).flex_none().px(px(9.)).py(px(4.)).rounded(px(4.));
            let b = b.bg(white(0.05)).hover(|s| s.bg(white(0.1))).text_size(px(12.)).line_height(px(15.)).text_color(color(VALUE)).child(sign);
            b.on_click(cx.listener(move |o, _, _, cx| o.edit(cx, |p| p.step(setting, up))))
        };
        let (shown, typed) = match setting.kind {
            Kind::Toggle => (if now == "true" { "On" } else { "Off" }.to_string(), false),
            Kind::Pick(_) => (now.replace('_', " "), false),
            _ if now.is_empty() => ("Empty".into(), true),
            _ => (now, true),
        };
        let value = button(setting.key, SharedString::from(format!("{}: {shown}", setting.title))).max_w(px(240.)).px(px(8.)).py(px(4.)).rounded(px(4.)).hover(|s| s.bg(white(0.05)));
        let value = value.font_family(MONO).text_size(px(12.)).line_height(px(15.)).text_color(color(if shown == "On" { accent() } else { VALUE })).truncate().child(shown);
        // Numbers can be typed; the others go to the next one.
        let value = value.on_click(cx.listener(move |o, _, window, cx| if typed { o.start_typing(Typing::Value(setting.key), window, cx) } else { o.edit(cx, |p| p.step(setting, true)) }));
        match setting.kind {
            Kind::Toggle | Kind::Text(_) => row.child(value),
            _ => row.child(press(false)).child(value).child(press(true)),
        }
    }

    /// What the test presses.
    pub fn press_blur(&mut self, key: &str, up: bool, cx: &mut Context<Self>) {
        if let Some(setting) = GROUPS.iter().flat_map(|g| g.1).find(|s| s.key == key) {
            self.edit(cx, |p| p.step(setting, up));
        }
    }
}
