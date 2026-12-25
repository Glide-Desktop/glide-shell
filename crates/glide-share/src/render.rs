use std::time::Duration;

use glide_theme::{Color, TextStyle, Tokens, motion::ease_out, shape};
use smithay::{
    backend::renderer::element::{
        Kind,
        memory::{MemoryRenderBuffer, MemoryRenderBufferRenderElement},
        utils::RescaleRenderElement,
    },
    utils::{Point, Scale},
};

use crate::i18n::{Key, t};
use crate::model::{APP_H, Control, Entry, Layout, PAD, Picker, ROW_H, Source, TITLE_H, WIDTH};
use crate::paint::{Painter, TextAlign};
use crate::raster::{Canvas, Rect, ShellRenderer, rect};

const OPEN_SCALE: f64 = 0.96;
const ICON: i32 = 28;
const ROW_PAD: i32 = 12;
const BADGE_W: i32 = 104;
const BADGE_H: i32 = 24;
const SWITCH_W: i32 = 36;
const SWITCH_H: i32 = 20;

pub type ShareRenderElement<R> = RescaleRenderElement<MemoryRenderBufferRenderElement<R>>;

pub struct Cache {
    reveal: glide_ui::Reveal,
    closing: bool,
    drawn: Option<(u64, MemoryRenderBuffer)>,
}

impl Default for Cache {
    fn default() -> Self {
        let mut reveal = glide_ui::Reveal::closed().with_ease(ease_out);
        reveal.open(glide_theme::motion::t3());
        Self { reveal, closing: false, drawn: None }
    }
}

impl Cache {
    fn duration(&self) -> Duration {
        if self.closing { glide_theme::motion::t2() } else { glide_theme::motion::t3() }
    }

    pub fn close(&mut self) {
        let opening = self.duration();
        self.reveal.close(opening);
        self.closing = true;
    }

    #[must_use]
    pub const fn is_closing(&self) -> bool {
        self.closing
    }

    pub fn tick(&mut self) -> bool {
        let duration = self.duration();
        self.reveal.settle(duration);
        !self.closing || self.reveal.is_visible(duration)
    }

    #[must_use]
    pub fn is_animating(&self) -> bool {
        self.reveal.is_animating(self.duration())
    }
}

fn state_key(picker: &Picker, layout: &Layout, tokens: &Tokens, icons: u64, theme: u64, scale: i32) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut state = std::hash::DefaultHasher::new();
    (picker.source, picker.cursor, picker.focus, picker.hovered, picker.screen()).hash(&mut state);
    (picker.can_start(), picker.scroll(), &picker.app, layout.panel.size.h).hash(&mut state);
    for screen in picker.screens() {
        screen.name.hash(&mut state);
    }
    for entry in picker.windows() {
        (entry.id, &entry.title, &entry.app, &entry.desktop, picker.marked(entry.id)).hash(&mut state);
    }
    (crate::i18n::language() as u64, crate::paint::painter_generation(), icons, theme, scale).hash(&mut state);
    (tokens.appearance == glide_theme::Appearance::Dark, tokens.acc_bg.to_buffer_bytes()).hash(&mut state);
    state.finish()
}

struct Sheet<'a> {
    canvas: Canvas<'static>,
    painter: &'a Painter,
    tokens: &'a Tokens,
    margin: i32,
}

impl Sheet<'_> {
    fn at(&self, area: Rect) -> Rect {
        rect(area.loc.x + self.margin, area.loc.y + self.margin, area.size.w, area.size.h)
    }

    fn fill(&mut self, area: Rect, color: Color, radius: f32) {
        let area = self.at(area);
        self.canvas.fill(area, color, radius);
    }

    fn text(&mut self, area: Rect, align: TextAlign, text: &str, color: Color, style: &TextStyle) {
        let area = self.at(area);
        self.canvas.text_in(self.painter, area, align, text, color, style);
    }

    fn button(&mut self, area: Rect, label: &str, (fill, ink): (Color, Color), radius: f32) {
        self.fill(area, fill, radius);
        self.text(area, TextAlign::Center, label, ink, &TextStyle::HEAD);
    }
}

#[must_use]
pub fn shadow_margin() -> i32 {
    crate::paint::shadow_fade_margin(52)
}

fn badge(source: Source, marked: bool) -> Option<Key> {
    match (source, marked) {
        (Source::Screen, true) => Some(Key::ShareHidden),
        (Source::Screen, false) => Some(Key::ShareVisible),
        (Source::Window, true) => Some(Key::SharePicked),
        (Source::Window, false) => None,
    }
}

fn draw_row(sheet: &mut Sheet<'_>, icons: &mut crate::icon::IconLoader, area: Rect, entry: &Entry, picker: &Picker) {
    let tokens = sheet.tokens;
    let marked = picker.marked(entry.id);
    let out = marked && picker.source == Source::Screen;
    let (x, y) = (area.loc.x + ROW_PAD, area.loc.y);
    let icon = sheet.at(rect(x, y + (ROW_H - ICON) / 2, ICON, ICON));
    let scale = sheet.canvas.scale;
    if let Some(pixels) = entry.app.as_deref().and_then(|app| icons.load(app, ICON * scale)) {
        sheet.canvas.blit_square(pixels, ICON, (icon.loc.x, icon.loc.y));
    } else {
        sheet.canvas.fill(icon, tokens.fill_2, shape::R2);
        let initial = crate::icon::fallback_initial(&entry.title);
        sheet.canvas.text_in(sheet.painter, icon, TextAlign::Center, &initial, tokens.fg_2, &TextStyle::HEAD);
    }
    let left = x + ICON + ROW_PAD;
    let width = area.loc.x + area.size.w - ROW_PAD * 2 - BADGE_W - left;
    let ink = if out { tokens.fg_3 } else { tokens.fg_1 };
    sheet.text(rect(left, y + 5, width, 20), TextAlign::Left, &entry.title, ink, &TextStyle::BODY);
    sheet.text(rect(left, y + 25, width, 18), TextAlign::Left, &entry.desktop, tokens.fg_3, &TextStyle::CAP);
    if let Some(key) = badge(picker.source, marked) {
        let at = rect(area.loc.x + area.size.w - ROW_PAD - BADGE_W, y + (ROW_H - BADGE_H) / 2, BADGE_W, BADGE_H);
        let ink = if marked { tokens.acc_soft_fg } else { tokens.fg_3 };
        if marked {
            sheet.fill(at, tokens.acc_soft, BADGE_H as f32 / 2.0);
        }
        sheet.text(at, TextAlign::Center, t(key), ink, &TextStyle::CAP);
    }
}

fn draw_cursor_switch(sheet: &mut Sheet<'_>, area: Rect, on: bool) {
    let tokens = sheet.tokens;
    let y = area.loc.y + (area.size.h - SWITCH_H) / 2;
    let track = if on { tokens.acc_bg } else { tokens.fill_3 };
    sheet.fill(rect(area.loc.x + 4, y, SWITCH_W, SWITCH_H), track, SWITCH_H as f32 / 2.0);
    let knob = SWITCH_H - 4;
    let x = area.loc.x + 4 + if on { SWITCH_W - knob - 2 } else { 2 };
    sheet.fill(rect(x, y + 2, knob, knob), tokens.switch_thumb(), knob as f32 / 2.0);
    let left = area.loc.x + 4 + SWITCH_W + 8;
    let label = rect(left, area.loc.y, area.loc.x + area.size.w - left, area.size.h);
    sheet.text(label, TextAlign::Left, t(Key::ShotCursor), tokens.fg_1, &TextStyle::BODY);
}

const fn radius_of(control: Control) -> f32 {
    match control {
        Control::Row(_) | Control::Source(_) => shape::R2,
        Control::Screen(_) | Control::Cursor | Control::Cancel | Control::Start => shape::R_ROUND,
    }
}

fn draw_control(
    sheet: &mut Sheet<'_>, icons: &mut crate::icon::IconLoader, picker: &Picker, control: Control, area: Rect,
) {
    let tokens = sheet.tokens;
    let radius = radius_of(control).min(area.size.h as f32 / 2.0);
    let tint = |on: bool| if on { (tokens.acc_soft, tokens.acc_soft_fg) } else { (Color([0.0; 4]), tokens.fg_2) };
    match control {
        Control::Source(source) => {
            let label = t(if source == Source::Screen { Key::ShareWholeScreen } else { Key::ShareWindow });
            let on = source == picker.source;
            let colors = if on { (tokens.segment_thumb(), tokens.fg_1) } else { (Color([0.0; 4]), tokens.fg_2) };
            sheet.button(rect(area.loc.x + 2, area.loc.y + 2, area.size.w - 4, area.size.h - 4), label, colors, radius);
        }
        Control::Screen(index) => {
            let name = picker.screens().get(index).map_or("", |screen| screen.name.as_str());
            sheet.button(area, name, tint(index == picker.screen()), radius);
        }
        Control::Row(index) => {
            if let Some(entry) = picker.windows().get(index) {
                draw_row(sheet, icons, area, entry, picker);
            }
        }
        Control::Cursor => draw_cursor_switch(sheet, area, picker.cursor),
        Control::Cancel => sheet.button(area, t(Key::ShotCancel), (tokens.fill_1, tokens.fg_1), radius),
        Control::Start if picker.can_start() => {
            sheet.button(area, t(Key::ShareStart), (tokens.acc_bg, tokens.acc_fg), radius);
        }
        Control::Start => sheet.button(area, t(Key::ShareStart), (tokens.fill_1, tokens.fg_4), radius),
    }
    if picker.hovered == Some(control) && (control != Control::Start || picker.can_start()) {
        let base = if control == Control::Start { tokens.acc_fg } else { tokens.fg_1 };
        sheet.fill(area, base.with_alpha(glide_theme::motion::ST_HOVER), radius);
    }
    if picker.focus == Some(control) {
        let area = sheet.at(area);
        sheet.canvas.stroke(area, 2.0, radius, tokens.acc_ring);
    }
}

fn draw(
    picker: &Picker, layout: &Layout, icons: &mut crate::icon::IconLoader, painter: &Painter, tokens: &Tokens,
    scale: i32,
) -> Option<Canvas<'static>> {
    let margin = shadow_margin();
    let size = (layout.panel.size.w, layout.panel.size.h);
    let layers = glide_theme::elevation::layers(glide_theme::elevation::Level::El3, tokens.appearance);
    let canvas = crate::raster::shadow(size, margin, shape::R4, &layers, scale)?;
    let mut sheet = Sheet { canvas, painter, tokens, margin };
    let panel = rect(0, 0, size.0, size.1);
    sheet.fill(panel, tokens.popover_bg, shape::R4);
    let edge = sheet.at(panel);
    sheet.canvas.stroke(edge, 1.0, shape::R4, tokens.line);

    let inner = WIDTH - PAD * 2;
    sheet.text(rect(PAD, PAD, inner, TITLE_H), TextAlign::Left, t(Key::ShareTitle), tokens.fg_1, &TextStyle::T2);
    let about = picker
        .app
        .as_ref()
        .map_or_else(|| t(Key::ShareAbout).to_string(), |app| t(Key::ShareAsked).replace("{app}", app));
    sheet.text(rect(PAD, PAD + TITLE_H, inner, APP_H), TextAlign::Left, &about, tokens.fg_2, &TextStyle::BODY);

    if let Some((_, first)) = layout.items.first() {
        sheet.fill(rect(first.loc.x, first.loc.y, inner, first.size.h), tokens.fill_1, shape::R2 + 2.0);
    }
    let hint = t(if picker.source == Source::Screen { Key::ShareHideHint } else { Key::SharePickHint });
    sheet.text(layout.hint, TextAlign::Left, hint, tokens.fg_2, &TextStyle::CAP);
    if picker.windows().is_empty() {
        sheet.text(layout.list, TextAlign::Center, t(Key::ShareNoWindows), tokens.fg_3, &TextStyle::BODY);
    }
    for (control, area) in &layout.items {
        draw_control(&mut sheet, icons, picker, *control, *area);
    }

    let shown = layout.items.iter().filter(|(control, _)| matches!(control, Control::Row(_))).count();
    let total = picker.windows().len();
    if shown < total {
        let height = layout.list.size.h;
        let span = |count: usize| (f64::from(height) * count as f64 / total as f64).round() as i32;
        let x = layout.list.loc.x + layout.list.size.w + 6;
        let thumb = rect(x, layout.list.loc.y + span(picker.scroll()), 4, span(shown));
        sheet.fill(thumb, tokens.fill_3, 2.0);
    }
    Some(sheet.canvas)
}

#[allow(clippy::too_many_arguments)] // one frame needs the renderer, the theme and where to draw
pub fn render<R: ShellRenderer>(
    cache: &mut Cache, picker: &Picker, renderer: &mut R, icons: &mut crate::icon::IconLoader, painter: &Painter,
    tokens: &Tokens, theme_revision: u64, area: Rect, scale: Scale<f64>, output_scale: i32,
) -> Option<ShareRenderElement<R>> {
    let openness = cache.reveal.value(cache.duration()).clamp(0.0, 1.0);
    if openness <= 0.0 {
        return None;
    }
    let layout = picker.layout(area);
    let key = state_key(picker, &layout, tokens, icons.generation(), theme_revision, output_scale);
    if cache.drawn.as_ref().is_none_or(|(drawn, _)| *drawn != key) {
        cache.drawn = draw(picker, &layout, icons, painter, tokens, output_scale).map(|canvas| (key, canvas.finish()));
    }
    let (_, buffer) = cache.drawn.as_ref()?;
    let margin = shadow_margin();
    let corner = layout.panel.loc - Point::from((margin, margin));
    let centre = layout.panel.loc + Point::from((layout.panel.size.w / 2, layout.panel.size.h / 2));
    let element = MemoryRenderBufferRenderElement::from_buffer(
        renderer,
        corner.to_f64().to_physical(scale),
        buffer,
        Some(openness as f32),
        None,
        None,
        Kind::Unspecified,
    )
    .ok()?;
    let grow = OPEN_SCALE + (1.0 - OPEN_SCALE) * openness;
    Some(RescaleRenderElement::from_element(element, centre.to_f64().to_physical(scale).to_i32_round(), grow))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Screen;

    #[test]
    #[ignore = "writes preview PNGs to $GLIDE_SHARE_PREVIEW"]
    fn preview() {
        let Some(dir) = std::env::var_os("GLIDE_SHARE_PREVIEW") else {
            return;
        };
        let painter = Painter::new(14.0, None);
        let area = Rect::new((0, 0).into(), (1280, 800).into());
        let entry =
            |id, title: &str, desktop: &str| Entry { id, title: title.into(), app: None, desktop: desktop.into() };
        let windows = vec![
            entry(1, "Terminal", "Desktop 1"),
            entry(2, "Passwords", "Desktop 1"),
            entry(3, "A very long document title that does not fit into the row at all, really not", "Desktop 2"),
        ];
        let screens =
            vec![Screen { name: "eDP-1".into(), windows }, Screen { name: "HDMI-A-1".into(), windows: Vec::new() }];
        for appearance in [glide_theme::Appearance::Dark, glide_theme::Appearance::Light] {
            let tokens = Tokens::new(appearance, glide_theme::Accent::Blue);
            for source in [Source::Screen, Source::Window] {
                let mut picker = Picker::new(Some("Firefox".into()), screens.clone(), 0, true);
                picker.activate(Control::Source(source));
                picker.activate(Control::Row(1));
                let mut icons = crate::icon::IconLoader::default();
                let canvas = draw(&picker, &picker.layout(area), &mut icons, &painter, &tokens, 2).expect("canvas");
                let (w, h) = ((canvas.w * canvas.scale) as u32, (canvas.h * canvas.scale) as u32);
                let image = glide_shell::image::Image::from_bgra(w, h, canvas.buf.clone()).expect("image");
                let file = format!("share-{source:?}-{appearance:?}.png").to_ascii_lowercase();
                std::fs::write(std::path::Path::new(&dir).join(file), image.png().expect("png")).expect("write");
            }
        }
    }
}
