use gpui::{
    AnyView, App, BoxShadow, Div, ElementId, FontWeight, Hsla, MouseButton, Pixels, Render, Role, SharedString, Stateful, Window, canvas, div,
    fill, point, prelude::*, px, rgb, size,
};

/// The colour chosen in the settings.
static ACCENT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(crate::settings::TEAL);

pub fn accent() -> u32 {
    ACCENT.load(std::sync::atomic::Ordering::Relaxed)
}

pub fn set_accent(hex: u32) {
    ACCENT.store(hex, std::sync::atomic::Ordering::Relaxed);
}

pub const RECORD: u32 = 0xFF4D5E;
pub const SCREENSHOT: u32 = 0x4DA3FF;
pub const PANEL: u32 = 0x141717;
pub const MONO: &str = "Consolas";

/// The overlay is drawn this much larger than its measurements; settings aren't.
pub fn s(v: f32) -> Pixels {
    px(v * 1.35)
}

pub fn color(hex: u32) -> Hsla {
    rgb(hex).into()
}

pub fn white(opacity: f32) -> Hsla {
    gpui::white().opacity(opacity)
}

pub fn line() -> Hsla {
    white(0.09)
}

pub fn muted() -> Hsla {
    white(0.58)
}

/// Icons from the font that both Windows 10 and 11 have.
pub mod glyph {
    pub const PLAY: &str = "\u{E768}";
    pub const PAUSE: &str = "\u{E769}";
    pub const BACK: &str = "\u{E892}";
    pub const FORWARD: &str = "\u{E893}";
    pub const TRIM: &str = "\u{E8C6}";
    pub const FOLDER: &str = "\u{E8B7}";
    pub const SETTINGS: &str = "\u{E713}";
    pub const RENAME: &str = "\u{E70F}";
    pub const DELETE: &str = "\u{E74D}";
    pub const CLOSE: &str = "\u{E711}";
    pub const CAMERA: &str = "\u{E722}";
    pub const VIDEO: &str = "\u{E714}";
    pub const RECORD: &str = "\u{E7C8}";
    pub const STOP: &str = "\u{E71A}";
    pub const QUIT: &str = "\u{E7E8}";
    pub const DOWN: &str = "\u{E70D}";
    pub const UP: &str = "\u{E70E}";
    pub const STAR: &str = "\u{E734}";
    pub const STARRED: &str = "\u{E735}";
    pub const CHECK: &str = "\u{E73E}";
}

pub fn icon(glyph: &'static str, size: Pixels) -> Div {
    div().flex_none().font_family("Segoe MDL2 Assets").text_size(size).line_height(size).child(glyph)
}

/// The start of everything that can be clicked: in the Tab order, with a name for screen readers and a ring when the keyboard is on it.
pub fn button(id: impl Into<ElementId>, name: impl Into<SharedString>) -> Stateful<Div> {
    div()
        .id(id)
        .role(Role::Button)
        .aria_label(name)
        .tab_index(0)
        .cursor_pointer()
        .border_1()
        .border_color(gpui::transparent_black())
        .focus_visible(|s| s.border_color(white(0.85)))
        // A click leaves the keyboard where it was, so Space still plays the clip.
        .on_mouse_down(MouseButton::Left, |_, window, _| window.prevent_default())
}

struct Tip(SharedString);

impl Render for Tip {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let look = div().px(px(8.)).py(px(4.)).rounded(px(4.)).bg(color(0x2A2B29)).border_1().border_color(line());
        look.text_size(px(12.)).text_color(gpui::white()).font_family("Segoe UI").child(self.0.clone())
    }
}

pub fn tip(text: impl Into<SharedString>) -> impl Fn(&mut Window, &mut App) -> AnyView {
    let text = text.into();
    move |_, cx| cx.new(|_| Tip(text.clone())).into()
}

/// A rounded button with an icon and a word.
pub fn chip(id: &'static str, name: &'static str, glyph: &'static str) -> Stateful<Div> {
    icon_chip(id, name, glyph).px(s(12.)).child(div().min_w_0().truncate().text_size(s(12.)).font_weight(FontWeight::MEDIUM).child(name))
}

pub fn icon_chip(id: &'static str, name: &'static str, glyph: &'static str) -> Stateful<Div> {
    let look = button(id, name).flex().items_center().gap(s(6.)).px(s(9.)).h(s(29.)).rounded(s(14.5));
    look.bg(white(0.09)).hover(|s| s.bg(white(0.16))).child(icon(glyph, s(12.)))
}

pub fn round(id: &'static str, name: &'static str, glyph: &'static str, size: f32) -> Stateful<Div> {
    let look = button(id, name).flex().flex_none().items_center().justify_center().size(s(size)).rounded_full();
    look.bg(white(0.09)).hover(|s| s.bg(white(0.16))).child(icon(glyph, s(size * 0.39))).tooltip(tip(name))
}

pub fn panel() -> Div {
    let look = div().rounded(s(23.8)).p(s(16.)).bg(color(PANEL).opacity(0.96)).border_1().border_color(line()).occlude();
    look.shadow(vec![BoxShadow::new(px(0.), s(15.), gpui::black().opacity(0.45)).blur_radius(s(40.))])
}

/// How full the replay is, as dots around the tile's icon.
pub fn ring(part: f32, tint: Hsla) -> impl IntoElement {
    let dots = move |bounds: gpui::Bounds<Pixels>, _: (), window: &mut Window, _: &mut App| {
        let (center, thick) = (bounds.center(), s(2.2));
        let radius = bounds.size.width / 2. - thick;
        let count = 90;
        for i in 0..(part.clamp(0., 1.) * count as f32) as usize {
            let angle = i as f32 / count as f32 * std::f32::consts::TAU;
            let at = center + point(radius * angle.sin(), -radius * angle.cos()) - point(thick / 2., thick / 2.);
            window.paint_quad(fill(gpui::bounds(at, size(thick, thick)), tint).corner_radii(thick / 2.));
        }
    };
    canvas(|_, _, _| (), dots).absolute().size_full()
}
