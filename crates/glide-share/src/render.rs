use std::collections::{HashMap, HashSet};
use std::hash::{Hash, Hasher};
use std::time::Duration;

use glide_theme::elevation::{self, Level};
use glide_theme::motion::{ST_HOVER, ease_io, ease_out, t1, t2, t3, t4};
use glide_theme::{Color, TextStyle, Tokens, shape};
use glide_ui::{HoverAnimation, Reveal, Tween};
use smithay::backend::renderer::element::memory::MemoryRenderBuffer;
use smithay::utils::{Logical, Point, Rectangle, Size};
use tiny_skia::{Paint, PathBuilder, PixmapMut, Stroke, StrokeDash, Transform};

use crate::grid::Area;
use crate::i18n::{Key, t};
use crate::icon::{IconLoader, fallback_initial};
use crate::model::{
    BAR_H, BAR_W, Control, Entry, HEAD_H, HEADER_H, LABEL_H, Picker, RULES, SHELF_PAD, Source, Stage, TILE_H, TILE_W,
    bar_item_rect, bar_items, scaled,
};
use crate::paint::{Painter, TextAlign};
use crate::raster::{Canvas, Rect, rect};

const HEAD_TOP: i32 = 4;
const TILE_TOP: i32 = 32;
const LABEL_TOP: i32 = TILE_TOP + TILE_H + 6;
const RING: i32 = 4;
const PILL_H: i32 = 28;
const SHELF_RISE: f64 = 24.0;
const BAR_RISE: f64 = 32.0;
const NEIGHBOUR: f64 = 0.5;
const NEIGHBOUR_HOVER: f64 = 0.35;
const TITLE_X: i32 = 13;
const TITLE_W: i32 = 320;
const TITLE_H: i32 = 34;
const GRID_BG: Color = Color([26.0 / 255.0, 26.0 / 255.0, 28.0 / 255.0, 1.0]);
const DARK: Color = Color([16.0 / 255.0, 15.0 / 255.0, 14.0 / 255.0, 1.0]);

const MONITOR: &str = "M3 5h18v12H3zM8 21h8M12 17v4";
const WINDOWS: &str = "M8 8h13v12H8zM8 12h13M4 16V4h13";
const TICK: &str = "m5 12 5 5 9-10";
const CROSS: &str = "M6 6l12 12M18 6 6 18";
const EYE: &str = "M2 12s3.6-7 10-7 10 7 10 7-3.6 7-10 7S2 12 2 12zM12 9a3 3 0 1 0 0 6 3 3 0 0 0 0-6z";
const EYE_OFF: &str = "M4 4l16 16M9.9 5.2A10.6 10.6 0 0 1 12 5c6.4 0 10 7 10 7a17 17 0 0 1-3 3.8M6.2 6.9A16.7 16.7 0 0 0 2 12s3.6 7 10 7a10 10 0 0 0 4.3-1M10 10.2a3 3 0 0 0 4 4";
const POINTER: &str = "M5 3l14 8-6 1.8L10 19z";
const POINTER_OFF: &str = "M4 4l16 16M8.5 5L19 11l-4 1.2M11 15l-1 4L6.5 8.5";

const STRONG_CALL: TextStyle = TextStyle { weight: 500, ..TextStyle::CALL };
const STRONG_CAP: TextStyle = TextStyle { weight: 500, ..TextStyle::CAP };
const HEAVY_CAP: TextStyle = TextStyle { weight: 600, ..TextStyle::CAP };
const BAR_LABEL: TextStyle = TextStyle { size_px: 11.5, line_height_px: 15.0, weight: 520, ..TextStyle::CAP };
const BUTTON: TextStyle = TextStyle { weight: 560, ..TextStyle::HEAD };
const TITLE: TextStyle = TextStyle {
    size_px: TextStyle::TOPBAR.size_px,
    line_height_px: TextStyle::TOPBAR.line_height_px,
    ..TextStyle::HEAD
};

#[derive(Debug, Clone)]
pub struct Placed {
    pub id: u64,
    pub at: Area,
    pub alpha: f32,
    pub over: Vec<Layer>,
}

#[derive(Debug, Clone)]
pub enum Layer {
    Paint {
        at: Area,
        buffer: MemoryRenderBuffer,
        of: Size<i32, Logical>,
        alpha: f32,
    },
    Picture {
        at: Area,
        alpha: f32,
        radius: f32,
        desk: Option<(usize, usize)>,
        ground: Color,
        over: Vec<Layer>,
        windows: Vec<Placed>,
    },
    Faded {
        at: Area,
        alpha: f32,
        edge: i32,
        layers: Vec<Layer>,
    },
}

impl Layer {
    fn moved(mut self, by: Point<f64, Logical>, fade: f32) -> Self {
        match &mut self {
            Self::Paint { at, alpha, .. } | Self::Picture { at, alpha, .. } | Self::Faded { at, alpha, .. } => {
                at.loc += by;
                *alpha *= fade;
            }
        }
        self
    }
}

#[derive(Debug)]
pub struct Scene {
    pub title: Option<Layer>,
    pub layers: Vec<Layer>,
    pub wall: f32,
    pub glass: Color,
}

#[derive(Debug, Default)]
struct Rasters {
    kept: HashMap<u64, MemoryRenderBuffer>,
    used: HashSet<u64>,
}

pub struct Cache {
    reveal: Reveal,
    closing: bool,
    page: Option<Tween>,
    scroll: Tween,
    frame: Option<(Area, Area, Tween)>,
    hiding: HashMap<u64, Tween>,
    hover: HoverAnimation<Control>,
    rasters: Rasters,
}

impl Default for Cache {
    fn default() -> Self {
        let mut reveal = Reveal::closed().with_ease(ease_out);
        reveal.open(t4());
        Self {
            reveal,
            closing: false,
            page: None,
            scroll: Tween::at(0.0),
            frame: None,
            hiding: HashMap::new(),
            hover: HoverAnimation::default(),
            rasters: Rasters::default(),
        }
    }
}

fn lerp(from: Area, to: Area, t: f64) -> Area {
    let mix = |a: f64, b: f64| (b - a).mul_add(t, a);
    Rectangle::new(
        Point::from((mix(from.loc.x, to.loc.x), mix(from.loc.y, to.loc.y))),
        Size::from((mix(from.size.w, to.size.w), mix(from.size.h, to.size.h))),
    )
}

impl Cache {
    fn duration(&self) -> Duration {
        if self.closing { t3() } else { t4() }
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
            || self.page.is_some_and(|page| page.is_animating(t3()))
            || self.scroll.is_animating(t3())
            || self.frame.is_some_and(|(.., tween)| tween.is_animating(t3()))
            || self.hiding.values().any(|tween| tween.is_animating(t2()))
            || self.hover.is_animating(t1())
    }

    fn follow(&mut self, picker: &Picker, stage: &Stage) {
        let page = picker.screen() as f64;
        self.page.get_or_insert_with(|| Tween::at(page)).retarget(page, t3(), ease_out);
        self.scroll.retarget(f64::from(picker.scroll()), t3(), ease_out);
        self.hover.set_with(picker.hovered, t1());
        for id in picker.hidden() {
            self.hiding.entry(*id).or_insert_with(|| Tween::at(0.0));
        }
        for (id, tween) in &mut self.hiding {
            tween.retarget(if picker.hidden().contains(id) { 1.0 } else { 0.0 }, t2(), ease_out);
        }
        self.hiding.retain(|_, tween| tween.target() > 0.0 || tween.is_animating(t2()));
        if picker.source == Source::Screen {
            self.frame = None;
            return;
        }
        let wanted = picker.stream(stage).0;
        match &mut self.frame {
            Some((_, to, _)) if *to == wanted => {}
            Some((from, to, tween)) => {
                *from = lerp(*from, *to, tween.value(t3(), ease_out));
                *to = wanted;
                tween.jump(0.0);
                tween.retarget(1.0, t3(), ease_out);
            }
            None => self.frame = Some((wanted, wanted, Tween::at(1.0))),
        }
    }

    fn openness(&self) -> f64 {
        self.reveal.value(self.duration()).clamp(0.0, 1.0)
    }

    fn hidden(&self, picker: &Picker, id: u64) -> f64 {
        let level = self.hiding.get(&id).filter(|_| picker.source == Source::Screen);
        level.map_or(0.0, |tween| tween.value(t2(), ease_out).clamp(0.0, 1.0))
    }

    fn hovered(&self, control: Control) -> f64 {
        ease_out(self.hover.level(control, t1()).clamp(0.0, 1.0))
    }
}

pub struct Look<'a> {
    pub painter: &'a Painter,
    pub tokens: &'a Tokens,
    pub icons: &'a mut IconLoader,
    pub theme: u64,
    pub scale: i32,
}

struct Easel<'a> {
    look: Look<'a>,
    rasters: &'a mut Rasters,
    base: u64,
}

fn hash(of: impl Hash) -> u64 {
    let mut state = std::hash::DefaultHasher::new();
    of.hash(&mut state);
    state.finish()
}

impl Easel<'_> {
    fn raster(
        &mut self, key: impl Hash, draw: impl FnOnce(&mut Look<'_>) -> Option<Canvas<'static>>,
    ) -> Option<MemoryRenderBuffer> {
        let key = hash((self.base, key));
        if !self.rasters.kept.contains_key(&key) {
            let canvas = draw(&mut self.look)?;
            self.rasters.kept.insert(key, canvas.finish());
        }
        self.rasters.used.insert(key);
        self.rasters.kept.get(&key).cloned()
    }

    fn paint(
        &mut self, key: impl Hash, at: Rect, alpha: f64, draw: impl FnOnce(&mut Look<'_>, &mut Canvas<'static>),
    ) -> Option<Layer> {
        if alpha <= 0.0 {
            return None;
        }
        let (w, h) = (at.size.w, at.size.h);
        let buffer = self.raster((key, w, h), |look| {
            let mut canvas = Canvas::new(w, h, look.scale)?;
            draw(look, &mut canvas);
            Some(canvas)
        })?;
        Some(Layer::Paint { at: at.to_f64(), buffer, of: at.size, alpha: alpha as f32 })
    }

    fn pill(
        &mut self, (glyph, label): (&'static str, &'static str), centre: Point<f64, Logical>, alpha: f64,
    ) -> Option<Layer> {
        if alpha <= 0.0 {
            return None;
        }
        let width = 8 + 14 + 6 + self.look.width(label, &STRONG_CAP) + 12;
        let margin = shadow_margin();
        let buffer = self.raster(("pill", label), |look| {
            let mut canvas = look.raised((width, PILL_H), PILL_H as f32 / 2.0, Level::El2)?;
            draw_glyph(&mut canvas, glyph, 14, (margin + 8, margin + 7), look.tokens.fg_1, 2.0);
            let text = rect(margin + 28, margin, width - 28, PILL_H);
            canvas.text_in(look.painter, text, TextAlign::Left, label, look.tokens.fg_1, &STRONG_CAP);
            Some(canvas)
        })?;
        let of = Size::from((width + margin * 2, PILL_H + margin * 2));
        let size = of.to_f64();
        let corner = Point::from(((centre.x - size.w / 2.0).round(), (centre.y - size.h / 2.0).round()));
        Some(Layer::Paint { at: Rectangle::new(corner, size), buffer, of, alpha: alpha as f32 })
    }
}

fn draw_glyph(canvas: &mut Canvas<'_>, path: &str, side: i32, at: (i32, i32), ink: Color, width: f32) {
    let svg = format!(
        r##"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24" fill="none" stroke="#fff" stroke-width="{width}" stroke-linecap="round" stroke-linejoin="round"><path d="{path}"/></svg>"##
    );
    if let Some(pixels) = crate::paint::render_svg_tinted(svg.as_bytes(), side * canvas.scale, ink) {
        canvas.blit_square(&pixels, side, at);
    }
}

impl Look<'_> {
    fn width(&self, text: &str, style: &TextStyle) -> i32 {
        self.painter.text_width_styled(text, style).ceil() as i32 + 1
    }

    fn dark(&self) -> bool {
        self.tokens.appearance == glide_theme::Appearance::Dark
    }

    fn dash(&self) -> Color {
        self.tokens.fg_1.with_alpha(if self.dark() { 0.62 } else { 0.55 })
    }

    fn veil(&self) -> Color {
        if self.dark() { DARK.with_alpha(0.16) } else { Color([1.0, 1.0, 1.0, 0.22]) }
    }

    fn app_icon(&mut self, canvas: &mut Canvas<'_>, app: Option<&str>, name: &str, side: i32, (x, y): (i32, i32)) {
        if let Some(pixels) = app.and_then(|app| self.icons.load(app, side * canvas.scale)) {
            canvas.blit_square(pixels, side, (x, y));
            return;
        }
        let at = rect(x, y, side, side);
        let style = if side > 20 { TextStyle::T3 } else { TextStyle { size_px: 10.0, ..HEAVY_CAP } };
        canvas.fill(at, self.tokens.fill_2, if side > 20 { shape::R2 } else { shape::R1 });
        canvas.text_in(self.painter, at, TextAlign::Center, &fallback_initial(name), self.tokens.fg_2, &style);
    }

    fn raised(&self, size: (i32, i32), radius: f32, level: Level) -> Option<Canvas<'static>> {
        let margin = shadow_margin();
        let layers = elevation::layers(level, self.tokens.appearance);
        let mut canvas = crate::raster::shadow(size, margin, radius, &layers, self.scale)?;
        let panel = rect(margin, margin, size.0, size.1);
        canvas.fill(panel, self.tokens.popover_bg, radius);
        canvas.stroke(panel, 1.0, radius, self.tokens.line);
        Some(canvas)
    }
}

#[must_use]
pub fn shadow_margin() -> i32 {
    crate::paint::shadow_fade_margin(52)
}

fn dashed(canvas: &mut Canvas<'static>, at: Rect, radius: f32, color: Color) {
    let (scale, inset) = (canvas.scale as f32, 0.75);
    let (left, top) = (at.loc.x as f32 + inset, at.loc.y as f32 + inset);
    let (w, h) = (at.size.w as f32 - inset * 2.0, at.size.h as f32 - inset * 2.0);
    let r = (radius - inset).clamp(0.0, w.min(h) / 2.0);
    let (right, bottom) = (left + w, top + h);
    let mut path = PathBuilder::new();
    path.move_to(left + r, top);
    path.line_to(right - r, top);
    path.quad_to(right, top, right, top + r);
    path.line_to(right, bottom - r);
    path.quad_to(right, bottom, right - r, bottom);
    path.line_to(left + r, bottom);
    path.quad_to(left, bottom, left, bottom - r);
    path.line_to(left, top + r);
    path.quad_to(left, top, left + r, top);
    path.close();
    let (width, height) = ((canvas.w * canvas.scale) as u32, (canvas.h * canvas.scale) as u32);
    let (Some(path), Some(mut pixmap)) = (path.finish(), PixmapMut::from_bytes(&mut canvas.buf, width, height)) else {
        return;
    };
    let [red, green, blue, alpha] = color.0;
    let mut paint = Paint::default();
    if let Some(bgra) = tiny_skia::Color::from_rgba(blue, green, red, alpha) {
        paint.set_color(bgra);
    }
    let stroke = Stroke { width: 1.5, dash: StrokeDash::new(vec![4.0, 3.0], 0.0), ..Stroke::default() };
    pixmap.stroke_path(&path, &paint, &stroke, Transform::from_scale(scale, scale), None);
}

fn action(picker: &Picker, id: u64) -> (&'static str, &'static str) {
    match (picker.source, picker.marked(id)) {
        (Source::Screen, false) => (EYE_OFF, t(Key::ShareHide)),
        (Source::Screen, true) => (EYE, t(Key::ShareShow)),
        (Source::Window, false) => (TICK, t(Key::SharePick)),
        (Source::Window, true) => (CROSS, t(Key::ShareDrop)),
    }
}

fn whole(area: Area) -> Rect {
    let (w, h) = (area.size.w.round().max(1.0) as i32, area.size.h.round().max(1.0) as i32);
    rect(area.loc.x.round() as i32, area.loc.y.round() as i32, w, h)
}

fn hover_cover(easel: &mut Easel<'_>, at: Rect, radius: f32, dim: f32, level: f64) -> Option<Layer> {
    easel.paint(("cover", radius.to_bits(), dim.to_bits()), at, level, |look, canvas| {
        canvas.fill(canvas.full(), DARK.with_alpha(dim), radius);
        canvas.stroke(canvas.full(), 3.0, radius, look.tokens.acc_bg);
    })
}

fn placed(easel: &mut Easel<'_>, cache: &Cache, picker: &Picker, entry: &Entry, at: Area, radius: f32) -> Placed {
    let openness = cache.openness();
    let hidden = cache.hidden(picker, entry.id) * if cache.closing { openness } else { 1.0 };
    let hover = cache.hovered(Control::Window(entry.id)) * openness;
    let gone = hidden * (1.0 - hover);
    let centre = at.loc + at.size.downscale(2.0).to_point();
    let mut over = Vec::new();
    over.extend(hover_cover(easel, whole(at), radius, 0.35, hover));
    let pointed = picker.hovered.filter(|control| matches!(control, Control::Window(_)));
    let quiet = pointed.map_or(1.0, |control| 1.0 - cache.hovered(control));
    over.extend(easel.pill((EYE_OFF, t(Key::ShareHidden)), centre, gone * quiet));
    over.extend(easel.paint(("gone", radius.to_bits()), whole(at), gone, |look, canvas| {
        canvas.fill(canvas.full(), look.veil(), radius);
        dashed(canvas, canvas.full(), radius, look.dash());
    }));
    Placed { id: entry.id, at, alpha: (1.0 - hidden) as f32, over }
}

fn offer(easel: &mut Easel<'_>, cache: &Cache, picker: &Picker, windows: &[Placed]) -> Vec<Layer> {
    let offered = windows.iter().filter_map(|placed| {
        let level = cache.hovered(Control::Window(placed.id)) * cache.openness();
        easel.pill(action(picker, placed.id), placed.at.loc + placed.at.size.downscale(2.0).to_point(), level)
    });
    offered.collect()
}

fn under(easel: &mut Easel<'_>, natural: Rect, at: Area, chosen: bool, alpha: f64) -> Option<Layer> {
    if alpha <= 0.0 {
        return None;
    }
    let (w, h) = (natural.size.w, natural.size.h);
    let margin = shadow_margin();
    let buffer = easel.raster(("under", w, h, chosen), |look| {
        let layers = elevation::layers(Level::El3, look.tokens.appearance);
        let mut canvas = crate::raster::shadow((w, h), margin, shape::R3, &layers, look.scale)?;
        let mut halo = |grow: i32, color: Color| {
            let at = rect(margin - grow, margin - grow, w + grow * 2, h + grow * 2);
            canvas.fill(at, color, shape::R3 + grow as f32);
        };
        if chosen {
            halo(5, look.tokens.acc_ring);
            halo(2, look.tokens.acc_bg);
        } else {
            halo(1, look.tokens.line_2);
        }
        Some(canvas)
    })?;
    let edge = f64::from(margin) * at.size.w / f64::from(w.max(1));
    let size = Size::from((at.size.w + edge * 2.0, at.size.h + edge * 2.0));
    let at = Rectangle::new(at.loc - Point::from((edge, edge)), size);
    let of = Size::from((w + margin * 2, h + margin * 2));
    Some(Layer::Paint { at, buffer, of, alpha: alpha as f32 })
}

fn header(easel: &mut Easel<'_>, picker: &Picker, at: Rect, alpha: f64) -> Option<Layer> {
    let (marked, all) = picker.counts();
    let count = |key: Key| t(key).replace("{n}", &marked.to_string()).replace("{all}", &all.to_string());
    let (glyph, summary) = match (picker.source, marked) {
        (Source::Screen, 0) => (EYE, t(Key::ShareSeesAll).to_string()),
        (Source::Screen, _) => (EYE_OFF, count(Key::ShareHiddenCount)),
        (Source::Window, 0) => (EYE_OFF, t(Key::SharePickedNone).to_string()),
        (Source::Window, _) => (EYE, count(Key::SharePickedCount)),
    };
    let hint = t(match picker.source {
        _ if all == 0 => Key::ShareNothingToHide,
        Source::Screen => Key::ShareHideHint,
        Source::Window => Key::SharePickHint,
    });
    let app = picker.app.clone();
    let key = ("header", glyph, summary.clone(), hint, app.as_ref().map(|app| (app.id.clone(), app.name.clone())));
    easel.paint(key, at, alpha, |look, canvas| {
        let ink = look.tokens.fg_1;
        let right = canvas.w;
        let summary_w = look.width(&summary, &STRONG_CALL);
        let text = rect(right - summary_w, 0, summary_w, HEADER_H);
        canvas.text_in(look.painter, text, TextAlign::Left, &summary, ink, &STRONG_CALL);
        draw_glyph(canvas, glyph, 16, (right - summary_w - 24, (HEADER_H - 16) / 2), ink, 1.8);
        let end = right - summary_w - 40;
        let mut left = 0;
        let mut pieces = vec![(t(Key::ShareAbout).to_string(), ink)];
        if let Some(app) = &app {
            look.app_icon(canvas, Some(&app.id), &app.name, 36, (0, 3));
            left = 48;
            let (before, after) = t(Key::ShareAsked).split_once("{app}").unwrap_or_default();
            pieces = vec![(before.into(), ink), (app.name.clone(), look.tokens.acc_soft_fg), (after.into(), ink)];
        }
        let mut x = left;
        for (piece, color) in pieces {
            let width = look.width(&piece, &TextStyle::T3) - 1;
            canvas.text_in(
                look.painter,
                rect(x, 0, (end - x).max(0), 22),
                TextAlign::Left,
                &piece,
                color,
                &TextStyle::T3,
            );
            x += width;
        }
        let below = rect(left, 22, (end - left).max(0), 19);
        canvas.text_in(look.painter, below, TextAlign::Left, hint, look.tokens.fg_2, &TextStyle::CALL);
    })
}

fn bar_item(look: &Look<'_>, canvas: &mut Canvas<'static>, picker: &Picker, (control, at): (Control, Rect)) {
    let tokens = look.tokens;
    let clear = Color([0.0; 4]);
    let tile = |on: bool| if on { (tokens.acc_soft, tokens.acc_soft_fg) } else { (clear, tokens.fg_2) };
    let cursor = if picker.cursor { (POINTER, Key::ShareCursorOn) } else { (POINTER_OFF, Key::ShareCursorOff) };
    let ((fill, ink), glyph, label, enabled) = match control {
        Control::Source(Source::Screen) => {
            (tile(picker.source == Source::Screen), Some(MONITOR), Key::ShareWholeScreen, true)
        }
        Control::Source(Source::Window) => {
            (tile(picker.source == Source::Window), Some(WINDOWS), Key::ShareWindow, true)
        }
        Control::Cursor => (tile(picker.cursor), Some(cursor.0), cursor.1, true),
        Control::Start if picker.can_start() => ((tokens.acc_bg, tokens.acc_fg), None, Key::ShareStart, true),
        Control::Start => ((tokens.fill_1, tokens.fg_4), None, Key::ShareStart, false),
        _ => ((tokens.fill_1, tokens.fg_1), None, Key::ShotCancel, true),
    };
    let radius = if glyph.is_some() { shape::R3 } else { shape::R2 };
    canvas.fill(at, fill, radius);
    if picker.hovered == Some(control) && enabled {
        canvas.fill(at, ink.with_alpha(ink.0[3] * ST_HOVER), radius);
    }
    if let Some(path) = glyph {
        draw_glyph(canvas, path, 20, (at.loc.x + (at.size.w - 20) / 2, at.loc.y + 5), ink, 1.8);
        let band = rect(at.loc.x, at.loc.y + 28, at.size.w, 15);
        canvas.text_in(look.painter, band, TextAlign::Center, t(label), ink, &BAR_LABEL);
    } else {
        canvas.text_in(look.painter, at, TextAlign::Center, t(label), ink, &BUTTON);
    }
    if picker.focus == Some(control) {
        focus_ring(look, canvas, at, radius);
    }
}

fn focus_ring(look: &Look<'_>, canvas: &mut Canvas<'static>, at: Rect, radius: f32) {
    let around = rect(at.loc.x - 4, at.loc.y - 4, at.size.w + 8, at.size.h + 8);
    canvas.stroke(around, 2.0, radius + 4.0, look.tokens.acc_bg);
}

fn bar(easel: &mut Easel<'_>, picker: &Picker, at: Rect, alpha: f64) -> Option<Layer> {
    if alpha <= 0.0 {
        return None;
    }
    let on_bar = |control: Option<Control>| control.filter(|control| bar_items().iter().any(|item| item.0 == *control));
    let state = (picker.source, picker.cursor, picker.can_start(), on_bar(picker.hovered), on_bar(picker.focus));
    let margin = shadow_margin();
    let buffer = easel.raster(("bar", state), |look| {
        let mut canvas = look.raised((BAR_W, BAR_H), shape::R4, Level::El3)?;
        for x in RULES {
            canvas.fill(rect(margin + x, margin + (BAR_H - 20) / 2, 1, 20), look.tokens.line_2, 0.0);
        }
        for (control, x, width) in bar_items() {
            let mut cell = bar_item_rect(control, x, width);
            cell.loc += Point::from((margin, margin));
            bar_item(look, &mut canvas, picker, (control, cell));
        }
        Some(canvas)
    })?;
    let at = rect(at.loc.x - margin, at.loc.y - margin, at.size.w + margin * 2, at.size.h + margin * 2);
    Some(Layer::Paint { at: at.to_f64(), buffer, of: at.size, alpha: alpha as f32 })
}

fn caption(
    easel: &mut Easel<'_>, glyph: &'static str, (name, note): (&str, &str), along: Along, y: f64, alpha: f64,
) -> Option<Layer> {
    let name_w = easel.look.width(name, &STRONG_CAP);
    let note_w = if note.is_empty() { 0 } else { easel.look.width(note, &STRONG_CAP) + 6 };
    let width = 20 + name_w + note_w;
    let x = match along {
        Along::Middle(x) => x - f64::from(width) / 2.0,
        Along::From(x) => x,
    };
    easel.paint(
        ("caption", glyph, name, note),
        rect(x.round() as i32, y.round() as i32, width, 16),
        alpha,
        |look, canvas| {
            draw_glyph(canvas, glyph, 14, (0, 1), look.tokens.fg_1, 2.0);
            let mut text = |x: i32, text: &str, ink: Color| {
                let band = rect(x, 0, (width - x).max(0), 16);
                canvas.text_in(look.painter, band, TextAlign::Left, text, ink, &STRONG_CAP);
            };
            text(20, name, look.tokens.fg_1);
            text(26 + name_w, note, look.tokens.fg_2);
        },
    )
}

#[derive(Clone, Copy)]
enum Along {
    Middle(f64),
    From(f64),
}

fn desk_name(desk: usize) -> String {
    t(Key::OverviewDesktop).replace("{}", &(desk + 1).to_string())
}

fn monitors(
    easel: &mut Easel<'_>, cache: &Cache, picker: &Picker, stage: &Stage, size: Size<i32, Logical>,
) -> Vec<Layer> {
    let openness = cache.openness();
    let grows = picker.shows_home();
    let at_page = cache.page.map_or(picker.screen() as f64, |page| page.value(t3(), ease_out));
    let bounds = Rectangle::from_size(size.to_f64());
    let mut order: Vec<usize> = (0..picker.screens().len()).collect();
    order.sort_by_key(|index| *index != picker.screen());
    let mut layers = Vec::new();
    for index in order {
        let (screen, page) = (&picker.screens()[index], picker.page(stage, index, at_page));
        let current = index == picker.screen();
        if !current && !page.overlaps(bounds) {
            continue;
        }
        let away = (index as f64 - at_page).abs().min(1.0);
        let lit = away.mul_add(cache.hovered(Control::Monitor(index)) * NEIGHBOUR_HOVER - NEIGHBOUR, 1.0);
        let (at, alpha) = if current && grows { (lerp(bounds, page, openness), lit) } else { (page, lit * openness) };
        let shown = lit * openness;
        let desk = picker.desk(index);
        let below = page.loc.y + page.size.h + 11.0;
        if current {
            let words = (screen.label.as_str(), desk_name(desk));
            let middle = Along::Middle(page.loc.x + page.size.w / 2.0);
            layers.extend(caption(easel, MONITOR, (words.0, &words.1), middle, below, shown));
        } else {
            let edge = Along::From(page.loc.x.max(0.0));
            layers.extend(caption(easel, MONITOR, (&screen.label, ""), edge, below, shown));
        }
        let k = at.size.w / f64::from(screen.size.w.max(1));
        let inside = Rectangle::from_size(at.size);
        let windows = screen.desks.get(desk).into_iter().flatten().rev().filter(|entry| !entry.minimized);
        let radius = shape::R3 * k as f32;
        let windows: Vec<Placed> = windows
            .map(|entry| placed(easel, cache, picker, entry, scaled(entry.frame, screen.size, inside), radius))
            .collect();
        layers.push(Layer::Picture {
            at,
            alpha: alpha as f32,
            radius: shape::R3 * if current && grows { openness as f32 } else { 1.0 },
            desk: Some((index, desk)),
            ground: Color([0.0, 0.0, 0.0, 1.0]),
            over: offer(easel, cache, picker, &windows),
            windows,
        });
        layers.extend(under(easel, whole(page), at, current, shown));
    }
    layers
}

fn stream(easel: &mut Easel<'_>, cache: &Cache, picker: &Picker, stage: &Stage) -> Vec<Layer> {
    let openness = cache.openness();
    let (natural, slots) = picker.stream(stage);
    let at = cache.frame.map_or(natural, |(from, to, tween)| lerp(from, to, tween.value(t3(), ease_out)));
    let mut layers = Vec::new();
    if slots.is_empty() {
        layers.extend(easel.paint("nothing", whole(at), openness, |look, canvas| {
            canvas.fill(canvas.full(), look.tokens.sunken_bg, shape::R3);
            canvas.stroke(canvas.full(), 1.0, shape::R3, look.tokens.line_2);
            let (middle, top) = (canvas.w / 2, (canvas.h - 111) / 2);
            canvas.fill(rect(middle - 28, top, 56, 56), look.tokens.fill_2, shape::R3);
            draw_glyph(canvas, WINDOWS, 26, (middle - 13, top + 15), look.tokens.fg_2, 1.8);
            let band = |y: i32, h: i32| rect(0, top + y, middle * 2, h);
            let (title, hint) = (t(Key::ShareEmptyTitle), t(Key::ShareEmptyHint));
            canvas.text_in(look.painter, band(68, 20), TextAlign::Center, title, look.tokens.fg_1, &TextStyle::HEAD);
            canvas.text_in(look.painter, band(92, 19), TextAlign::Center, hint, look.tokens.fg_2, &TextStyle::CALL);
        }));
        return layers;
    }
    let name = match slots.len() {
        1 => t(Key::ShareOneWindow).to_string(),
        many => t(Key::ShareManyWindows).replace("{}", &many.to_string()),
    };
    let middle = Along::Middle(at.loc.x + at.size.w / 2.0);
    layers.extend(caption(easel, WINDOWS, (&name, ""), middle, at.loc.y + at.size.h + 11.0, openness));
    let (x, y) = (at.size.w / natural.size.w, at.size.h / natural.size.h);
    let many = slots.len() > 1;
    let windows: Vec<Placed> = slots
        .into_iter()
        .filter_map(|(id, slot)| {
            let slot = Rectangle::new(
                Point::from((slot.loc.x * x, slot.loc.y * y)),
                Size::from((slot.size.w * x, slot.size.h * y)),
            );
            let entry = picker.entry(id)?;
            let radius = shape::R3 * (slot.size.w / f64::from(entry.frame.size.w.max(1))) as f32;
            Some(placed(easel, cache, picker, entry, slot, radius))
        })
        .collect();
    let ground = if many { GRID_BG } else { easel.look.tokens.sunken_bg };
    let over = offer(easel, cache, picker, &windows);
    layers.push(Layer::Picture { at, alpha: openness as f32, radius: shape::R3, desk: None, ground, over, windows });
    layers.extend(under(easel, whole(natural), at, true, openness));
    layers
}

fn tile(easel: &mut Easel<'_>, cache: &Cache, picker: &Picker, entry: &Entry, x: i32) -> Vec<Layer> {
    let control = Control::Tile(entry.id);
    let focused = picker.focus == Some(control);
    let hover = if focused { 1.0 } else { cache.hovered(control) };
    let hidden = cache.hidden(picker, entry.id);
    let gone = hidden * (1.0 - hover);
    let chosen = picker.source == Source::Window && picker.marked(entry.id);
    let at = rect(x, TILE_TOP, TILE_W, TILE_H);
    let centre = at.to_f64().loc + Point::from((f64::from(TILE_W) / 2.0, f64::from(TILE_H) / 2.0));
    let around = rect(x - RING - 2, TILE_TOP - RING - 2, TILE_W + RING * 2 + 4, TILE_H + RING * 2 + 4);
    let inner = rect(RING + 2, RING + 2, TILE_W, TILE_H);
    let mut layers = Vec::new();
    layers.extend(easel.pill(action(picker, entry.id), centre, hover));
    if chosen {
        layers.extend(easel.paint("picked", rect(x + TILE_W - 28, TILE_TOP + 6, 22, 22), 1.0, |look, canvas| {
            canvas.fill(canvas.full(), look.tokens.acc_bg, 11.0);
            draw_glyph(canvas, TICK, 12, (5, 5), look.tokens.acc_fg, 3.2);
        }));
    }
    layers.extend(hover_cover(easel, at, shape::R2, 0.45, hover));
    layers.extend(easel.paint("tile-gone", at, gone, |look, canvas| {
        dashed(canvas, canvas.full(), shape::R2, look.dash());
        draw_glyph(canvas, EYE_OFF, 18, ((TILE_W - 18) / 2, 26), look.tokens.fg_1, 1.8);
        let band = rect(0, 48, TILE_W, 16);
        canvas.text_in(look.painter, band, TextAlign::Center, t(Key::ShareHidden), look.tokens.fg_1, &STRONG_CAP);
    }));
    if chosen || focused {
        layers.extend(easel.paint(("tile-ring", chosen, focused), around, 1.0, |look, canvas| {
            if chosen {
                let ring = rect(inner.loc.x - 3, inner.loc.y - 3, TILE_W + 6, TILE_H + 6);
                canvas.stroke(ring, 3.0, shape::R2 + 3.0, look.tokens.acc_bg);
            }
            if focused {
                focus_ring(look, canvas, inner, shape::R2);
            }
        }));
    }
    let seen = 1.0 - hidden;
    layers.extend(easel.paint("tile-line", at, seen, |look, canvas| {
        canvas.stroke(canvas.full(), 1.0, shape::R2, look.tokens.line_2);
    }));
    let height = f64::from(TILE_W) * f64::from(entry.frame.size.h) / f64::from(entry.frame.size.w.max(1));
    let whole_window = Rectangle::from_size(Size::from((f64::from(TILE_W), height)));
    if seen > 0.0 {
        layers.push(Layer::Picture {
            at: at.to_f64(),
            alpha: seen as f32,
            radius: shape::R2,
            desk: None,
            ground: easel.look.tokens.win_bg,
            over: Vec::new(),
            windows: vec![Placed { id: entry.id, at: whole_window, alpha: 1.0, over: Vec::new() }],
        });
    }
    let label = rect(x, LABEL_TOP, TILE_W, LABEL_H);
    let away = picker.source == Source::Screen && picker.marked(entry.id);
    layers.extend(easel.paint(("label", &entry.title, &entry.app, away), label, 1.0, |look, canvas| {
        look.app_icon(canvas, entry.app.as_deref(), &entry.title, 16, (2, 1));
        let ink = if away { look.tokens.fg_2 } else { look.tokens.fg_1 };
        let band = rect(24, 0, TILE_W - 26, LABEL_H);
        canvas.text_in(look.painter, band, TextAlign::Left, &entry.title, ink, &TextStyle::CAP);
    }));
    layers
}

fn shelf(easel: &mut Easel<'_>, cache: &Cache, picker: &Picker, at: Rect, alpha: f64) -> Vec<Layer> {
    let groups = picker.groups();
    let mut layers = Vec::new();
    if groups.is_empty() {
        let band = rect(0, 0, at.size.w, 42);
        layers.extend(easel.paint("empty", band, alpha, |look, canvas| {
            let (title, hint) = (t(Key::ShareNoWindows), t(Key::ShareOnlyDesktop));
            let (top, below) = (rect(0, 0, canvas.w, 20), rect(0, 22, canvas.w, 19));
            canvas.text_in(look.painter, top, TextAlign::Center, title, look.tokens.fg_1, &TextStyle::HEAD);
            canvas.text_in(look.painter, below, TextAlign::Center, hint, look.tokens.fg_2, &TextStyle::CALL);
        }));
        let by = (at.loc + Point::from((0, 34))).to_f64();
        return layers.into_iter().map(|layer| layer.moved(by, 1.0)).collect();
    }
    let overflows = Picker::overflows(&groups, at.size.w);
    let start = picker.shelf_start(&groups, at.size.w) - cache.scroll.value(t3(), ease_out).round() as i32;
    let many = picker.source == Source::Window && picker.screens().len() > 1;
    let in_view = |x: i32, width: i32| x + width > -RING && x < at.size.w + RING;
    for group in &groups {
        let on = picker.source == Source::Screen && picker.desk(group.screen) == group.desk;
        let name = match picker.screens().get(group.screen).filter(|_| many) {
            Some(screen) => format!("{} \u{b7} {}", screen.label, desk_name(group.desk)),
            None => desk_name(group.desk),
        };
        if in_view(start + group.x, group.width) {
            let head = rect(start + group.x, HEAD_TOP, group.width, HEAD_H);
            let lit = on || picker.hovered == Some(Control::Desk(group.screen, group.desk));
            layers.extend(easel.paint(("head", &name, on, lit), head, 1.0, |look, canvas| {
                let ink = if lit { look.tokens.fg_1 } else { look.tokens.fg_2 };
                let style = if on { HEAVY_CAP } else { TextStyle::CAP };
                let width = look.width(&name, &style).min(canvas.w - 22).max(0);
                canvas.text_in(look.painter, rect(0, 0, width, HEAD_H), TextAlign::Left, &name, ink, &style);
                let (color, thick) = if on { (look.tokens.acc_text, 2) } else { (look.tokens.line_2, 1) };
                canvas.fill(rect(width + 10, (HEAD_H - thick) / 2, canvas.w - width - 10, thick), color, 1.0);
            }));
        }
        for (id, x) in &group.tiles {
            if let Some(entry) = picker.entry(*id).filter(|_| in_view(start + x, TILE_W)) {
                layers.extend(tile(easel, cache, picker, entry, start + x));
            }
        }
    }
    if overflows {
        return vec![Layer::Faded { at: at.to_f64(), alpha: alpha as f32, edge: SHELF_PAD, layers }];
    }
    layers.into_iter().map(|layer| layer.moved(at.loc.to_f64(), alpha as f32)).collect()
}

#[must_use]
pub fn scene(cache: &mut Cache, picker: &Picker, look: Look<'_>, size: Size<i32, Logical>) -> Option<Scene> {
    let openness = cache.openness();
    let show = ease_io(cache.reveal.linear(cache.duration()).clamp(0.0, 1.0));
    if cache.closing && show <= 0.0 {
        return None;
    }
    let stage = Stage::new(size);
    cache.follow(picker, &stage);
    let base = hash((
        (crate::i18n::language() as u64, crate::paint::painter_generation(), look.icons.generation()),
        (look.theme, look.scale, look.dark(), look.tokens.acc_bg.to_buffer_bytes()),
    ));
    let mut rasters = std::mem::take(&mut cache.rasters);
    let mut easel = Easel { look, rasters: &mut rasters, base };
    let rising =
        |at: Rect, rise: f64| rect(at.loc.x, at.loc.y + (rise * (1.0 - openness)).round() as i32, at.size.w, at.size.h);

    let title = easel.paint("title", rect(0, 0, TITLE_W, TITLE_H), show, |look, canvas| {
        let band = rect(TITLE_X, 0, TITLE_W - TITLE_X, TITLE_H);
        canvas.text_in(look.painter, band, TextAlign::Left, t(Key::ShareTitle), look.tokens.shell_fg, &TITLE);
    });
    let mut layers: Vec<Layer> = header(&mut easel, picker, stage.header, show).into_iter().collect();
    layers.extend(bar(&mut easel, picker, rising(stage.bar, BAR_RISE), openness));
    layers.extend(shelf(&mut easel, cache, picker, rising(stage.shelf, SHELF_RISE), openness));
    layers.extend(match picker.source {
        Source::Screen => monitors(&mut easel, cache, picker, &stage, size),
        Source::Window => stream(&mut easel, cache, picker, &stage),
    });
    let glass = easel.look.tokens.shell_bg;
    let grows = picker.shows_home();
    let used = std::mem::take(&mut rasters.used);
    rasters.kept.retain(|key, _| used.contains(key));
    cache.rasters = rasters;
    let level = if grows { show } else { openness } as f32;
    Some(Scene { title, layers, wall: if grows { 1.0 } else { level }, glass: glass.with_alpha(glass.0[3] * level) })
}
