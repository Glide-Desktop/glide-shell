use glide_layout::{ClusterFrame, OverviewSlot, WindowId, WorkspaceId, compute_cluster_layout};
use glide_theme::{OverviewTheme, TextStyle, spacing::SP2};
use smithay::{
    backend::renderer::element::memory::MemoryRenderBuffer,
    utils::{Logical, Point, Rectangle, Scale, Size},
};

use super::{
    Cluster, Entry, Glide, OverviewElement, PerScale, RasterKey, hover_anim, place_in, slide, to_smithay_rect,
};
use crate::{
    paint::{Painter, TextAlign},
    raster::{Canvas, ShellRenderer, rect},
};
use glide_shell::i18n::{Key, t, window_count};

const GAP: i32 = 24;
const TILE_GAP: i32 = 16;
const PAD_X: i32 = 16;
const PAD_TOP: i32 = 12;
const PAD_BOTTOM: i32 = 16;
const HEADER: i32 = 28;
const HEADER_GAP: i32 = 12;
const MIN_WIDTH: i32 = 160;
const RADIUS: f32 = 18.0;
const RING: i32 = 3;
const TINT: f32 = 0.34;
const FIELD: (i32, i32) = (412, 96);
const FIELD_DASH: i32 = 2;
const PLUS: i32 = 20;
const PLUS_GAP: i32 = 6;
const FIELD_LINE: i32 = 19;
const COUNT: TextStyle = TextStyle::CAP;
const FIELD_TEXT: TextStyle = TextStyle { weight: 570, ..TextStyle::CALL };
const PLUS_SVG: &str = "<svg xmlns='http://www.w3.org/2000/svg' viewBox='0 0 24 24' fill='none' stroke='black' stroke-width='1.75' stroke-linecap='round'><path d='M12 5v14M5 12h14'/></svg>";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClusterInfo {
    pub kind: Cluster,
    pub workspace: WorkspaceId,
    pub name: String,
    pub windows: usize,
}

type Raster = ((i32, i32), RasterKey, MemoryRenderBuffer);

#[derive(Debug)]
pub(super) struct Panel {
    pub(super) kind: Cluster,
    pub(super) workspace: WorkspaceId,
    pub(super) target: Rectangle<i32, Logical>,
    title: (String, String),
    glide: Option<Glide>,
    face: PerScale<((String, String), Raster)>,
    armed: PerScale<Raster>,
}

impl Panel {
    pub(super) fn target_now(&self) -> Rectangle<f64, Logical> {
        self.glide.as_ref().map_or_else(|| self.target.to_f64(), |glide| glide.now(self.target))
    }
}

#[derive(Debug)]
pub(super) struct Clusters {
    infos: Option<Vec<ClusterInfo>>,
    stale: bool,
    pub(super) panels: Vec<Panel>,
    drop: glide_ui::HoverAnimation<Cluster>,
    field: glide_ui::Tween,
    dashed: PerScale<Raster>,
    armed: PerScale<Raster>,
}

impl Clusters {
    pub(super) fn new(infos: Option<Vec<ClusterInfo>>) -> Self {
        Self {
            infos,
            stale: false,
            panels: Vec::new(),
            drop: glide_ui::HoverAnimation::default(),
            field: glide_ui::Tween::at(0.0),
            dashed: PerScale::default(),
            armed: PerScale::default(),
        }
    }

    pub(super) const fn is_on(&self) -> bool {
        self.infos.is_some()
    }

    pub(super) fn set_infos(&mut self, infos: Option<Vec<ClusterInfo>>) {
        self.stale |= self.infos != infos;
        self.infos = infos;
    }

    pub(super) fn take_stale(&mut self) -> bool {
        std::mem::take(&mut self.stale)
    }

    pub(super) fn set_field(&mut self, open: bool) {
        self.field.retarget(if open { 1.0 } else { 0.0 }, slide(), glide_theme::motion::ease_out);
    }

    pub(super) fn field_level(&self) -> f64 {
        self.field.value(slide(), glide_theme::motion::ease_out)
    }

    pub(super) fn set_drop(&mut self, cluster: Option<Cluster>) {
        self.drop.set_with(cluster, hover_anim());
    }

    #[cfg(test)]
    pub(super) fn dropping(&self) -> Option<Cluster> {
        self.drop.target()
    }

    pub(super) fn is_animating(&self) -> bool {
        self.field.is_animating(slide())
            || self.drop.is_animating(hover_anim())
            || self.panels.iter().any(|panel| panel.glide.as_ref().is_some_and(Glide::is_running))
    }

    pub(super) fn arrange(
        &mut self, entries: &[&Entry], workspace: WorkspaceId, area: glide_layout::Rectangle, theme: &OverviewTheme,
    ) -> Option<Vec<OverviewSlot>> {
        let infos: Vec<&ClusterInfo> =
            self.infos.as_deref()?.iter().filter(|info| info.workspace == workspace).collect();
        let sizes = |kind: Cluster| -> Vec<(WindowId, glide_layout::Size)> {
            let known = |entry: &Entry| {
                let own = entry.group.map_or(Cluster::Loose, Cluster::Group);
                if infos.iter().any(|info| info.kind == own) { own } else { Cluster::Loose }
            };
            entries
                .iter()
                .filter(|entry| known(entry) == kind)
                .map(|entry| (entry.id, glide_layout::Size::new(entry.frame.size.w, entry.frame.size.h)))
                .collect()
        };
        let windows: Vec<_> = infos.iter().map(|info| sizes(info.kind)).collect();
        if windows.iter().any(Vec::is_empty) || windows.iter().map(Vec::len).sum::<usize>() != entries.len() {
            return None;
        }
        let options = glide_layout::OverviewOptions { gap: TILE_GAP, ..super::options(theme) };
        let label_strip = (options.label_height + options.label_offset).max(0);
        let frame = ClusterFrame {
            gap: GAP,
            insets: glide_layout::Insets {
                top: PAD_TOP + HEADER + HEADER_GAP,
                bottom: (PAD_BOTTOM - label_strip).max(0),
                left: PAD_X,
                right: PAD_X,
            },
            min_width: MIN_WIDTH,
        };
        let placed = compute_cluster_layout(&windows, area, &options, &frame)?;
        let mut slots = Vec::with_capacity(entries.len());
        for (info, slot) in infos.into_iter().zip(placed) {
            self.panels.push(Panel {
                kind: info.kind,
                workspace,
                target: to_smithay_rect(slot.rect),
                title: (info.name.clone(), window_count(info.windows)),
                glide: None,
                face: PerScale::default(),
                armed: PerScale::default(),
            });
            slots.extend(slot.windows);
        }
        Some(slots)
    }

    pub(super) fn inherit(&mut self, old: Vec<Panel>) {
        for mut old in old {
            let same = |panel: &&mut Panel| panel.kind == old.kind && panel.workspace == old.workspace;
            if let Some(panel) = self.panels.iter_mut().find(same) {
                panel.glide =
                    if old.target == panel.target { old.glide.take() } else { Some(Glide::from(old.target_now())) };
                panel.face = old.face;
                panel.armed = old.armed;
            }
        }
    }

    pub(super) fn render_panel<R: ShellRenderer>(
        &mut self, renderer: &mut R, (index, at): (usize, Rectangle<f64, Logical>),
        (theme, painter): (&OverviewTheme, &Painter), (active, alpha): (bool, f32),
        (scale, output_scale): (Scale<f64>, i32),
    ) -> Vec<OverviewElement<R>> {
        let panel = &mut self.panels[index];
        let size = (panel.target.size.w, panel.target.size.h);
        let key = RasterKey::new(theme, output_scale);
        let fresh = |(title, (at, cached, _)): &((String, String), Raster)| {
            *title == panel.title && *at == size && *cached == key
        };
        if !panel.face.get(&output_scale).is_some_and(fresh)
            && let Some(memory) = draw_face(theme, painter, &panel.title, size, output_scale)
        {
            panel.face.insert(output_scale, (panel.title.clone(), (size, key, memory)));
        }
        let level = if active { self.drop.level(panel.kind, hover_anim()) } else { 0.0 };
        let face = panel.face.get(&output_scale).map(|(_, (_, _, memory))| memory);
        let mut drawn: Vec<OverviewElement<R>> = face
            .and_then(|memory| place_in(renderer, at, size, memory, alpha, scale))
            .map(OverviewElement::Buffer)
            .into_iter()
            .collect();
        drawn.extend(armed(renderer, &mut panel.armed, (theme, key), (at, size), (alpha * level as f32, scale)));
        drawn
    }

    pub(super) fn render_field<R: ShellRenderer>(
        &mut self, renderer: &mut R, at: Rectangle<i32, Logical>, (theme, painter): (&OverviewTheme, &Painter),
        alpha: f32, (scale, output_scale): (Scale<f64>, i32),
    ) -> Vec<OverviewElement<R>> {
        let alpha = alpha * glide_theme::motion::assist(self.field_level()) as f32;
        if alpha <= 0.0 {
            return Vec::new();
        }
        let size = (at.size.w, at.size.h);
        let key = RasterKey::new(theme, output_scale);
        if self.dashed.get(&output_scale).is_none_or(|(at, cached, _)| *at != size || *cached != key)
            && let Some(canvas) = draw_field(theme, painter, size, output_scale)
        {
            self.dashed.insert(output_scale, (size, key, canvas.finish()));
        }
        let mut drawn: Vec<OverviewElement<R>> = self
            .dashed
            .get(&output_scale)
            .and_then(|(_, _, memory)| place_in(renderer, at.to_f64(), size, memory, alpha, scale))
            .map(OverviewElement::Buffer)
            .into_iter()
            .collect();
        let level = self.drop.level(Cluster::New, hover_anim()) as f32;
        drawn.extend(armed(renderer, &mut self.armed, (theme, key), (at.to_f64(), size), (alpha * level, scale)));
        drawn
    }
}

pub(super) fn field_rect(grid: Rectangle<i32, Logical>, padding: i32) -> Rectangle<i32, Logical> {
    let w = FIELD.0.min(grid.size.w - padding * 2).max(1);
    let x = grid.loc.x + (grid.size.w - w) / 2;
    rect(x, grid.loc.y + grid.size.h - padding.min(grid.size.h / 4) - FIELD.1, w, FIELD.1)
}

pub(super) fn above_field(mut grid: Rectangle<i32, Logical>) -> Rectangle<i32, Logical> {
    grid.size.h = (grid.size.h - FIELD.1 - GAP).max(1);
    grid
}

fn armed<R: ShellRenderer>(
    renderer: &mut R, cache: &mut PerScale<Raster>, (theme, key): (&OverviewTheme, RasterKey),
    (at, size): (Rectangle<f64, Logical>, (i32, i32)), (alpha, scale): (f32, Scale<f64>),
) -> Option<OverviewElement<R>> {
    if alpha <= 0.0 {
        return None;
    }
    let output_scale = key.output_scale;
    if cache.get(&output_scale).is_none_or(|(at, cached, _)| *at != size || *cached != key)
        && let Some(memory) = draw_armed(theme, size, output_scale)
    {
        cache.insert(output_scale, (size, key, memory));
    }
    let (_, _, memory) = cache.get(&output_scale)?;
    let ring = f64::from(RING);
    let outer = Rectangle::new(
        Point::from((at.loc.x - ring, at.loc.y - ring)),
        Size::from((at.size.w + ring * 2.0, at.size.h + ring * 2.0)),
    );
    place_in(renderer, outer, (size.0 + RING * 2, size.1 + RING * 2), memory, alpha, scale).map(OverviewElement::Buffer)
}

fn draw_armed(theme: &OverviewTheme, (w, h): (i32, i32), scale: i32) -> Option<MemoryRenderBuffer> {
    let mut c = Canvas::new(w + RING * 2, h + RING * 2, scale)?;
    let tint = theme.highlight.with_alpha(theme.highlight.0[3] * TINT);
    c.fill(rect(RING, RING, w, h), tint, RADIUS);
    c.stroke(c.full(), RING as f32, RADIUS + RING as f32, theme.highlight);
    Some(c.finish())
}

fn draw_face(
    theme: &OverviewTheme, painter: &Painter, (name, count): &(String, String), (w, h): (i32, i32), scale: i32,
) -> Option<MemoryRenderBuffer> {
    Some(paint_face(theme, painter, (name, count), (w, h), scale)?.finish())
}

fn paint_face(
    theme: &OverviewTheme, painter: &Painter, (name, count): (&str, &str), (w, h): (i32, i32), scale: i32,
) -> Option<Canvas<'static>> {
    let mut c = Canvas::new(w, h, scale)?;
    let soften = |colour: glide_theme::Color, share: f32| colour.with_alpha(colour.0[3] * share);
    c.fill(c.full(), soften(theme.strip_add, 0.67), RADIUS);
    c.stroke(c.full(), 1.0, RADIUS, soften(theme.strip_add_border, 0.8));
    let (left, right, top, bottom) = (PAD_X, w - PAD_X, PAD_TOP, PAD_TOP + HEADER);
    let count_w = painter.text_width_styled(count, &COUNT).ceil() as i32 + 1;
    let name_w = painter.text_width_styled(name, &TextStyle::HEAD).ceil() as i32 + 1;
    let name_right = (left + name_w).min(right - count_w - SP2).max(left);
    c.text(painter, (left, name_right, top, bottom), TextAlign::Left, name, theme.label_color, &TextStyle::HEAD);
    let band = (name_right + SP2, right.max(name_right + SP2), top, bottom);
    c.text(painter, band, TextAlign::Left, count, soften(theme.label_color, 0.8), &COUNT);
    Some(c)
}

fn draw_field(theme: &OverviewTheme, painter: &Painter, (w, h): (i32, i32), scale: i32) -> Option<Canvas<'static>> {
    let mut c = Canvas::new(w, h, scale)?;
    let (inset, side) = (FIELD_DASH as f32 / 2.0, w.max(h));
    let dashed = format!(
        "<svg xmlns='http://www.w3.org/2000/svg' viewBox='0 0 {side} {side}'><rect x='{inset}' y='{inset}' width='{}' height='{}' rx='{}' fill='none' stroke='black' stroke-width='{FIELD_DASH}' stroke-dasharray='6 5'/></svg>",
        w - FIELD_DASH,
        h - FIELD_DASH,
        RADIUS - inset,
    );
    let line = theme.label_color.with_alpha(0.55);
    if let Some(pixels) = glide_paint::render_svg_tinted(dashed.as_bytes(), side * scale, line) {
        c.blit_square(&pixels, side, (0, 0));
    }
    let top = (h - PLUS - PLUS_GAP - FIELD_LINE) / 2;
    if let Some(pixels) = glide_paint::render_svg_tinted(PLUS_SVG.as_bytes(), PLUS * scale, theme.label_color) {
        c.blit_square(&pixels, PLUS, ((w - PLUS) / 2, top));
    }
    let line = top + PLUS + PLUS_GAP;
    let text = t(Key::GroupNew);
    c.text(
        painter,
        (PAD_X, w - PAD_X, line, line + FIELD_LINE),
        TextAlign::Center,
        text,
        theme.label_color,
        &FIELD_TEXT,
    );
    Some(c)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "writes preview PNGs to $GLIDE_OVERVIEW_PREVIEW"]
    fn cluster_preview() {
        use glide_shell::image::Image;
        let Some(dir) = std::env::var_os("GLIDE_OVERVIEW_PREVIEW") else {
            return;
        };
        let painter = Painter::new(14.0, None);
        let scale = 2;
        for appearance in [glide_theme::Appearance::Dark, glide_theme::Appearance::Light] {
            let tokens = glide_theme::Tokens::new(appearance, glide_theme::Accent::Blue);
            let theme = OverviewTheme::from_tokens(&tokens);
            let mut sheet = Canvas::new(900, 260, scale).expect("sheet");
            sheet.fill(sheet.full(), theme.dim.with_alpha(1.0), 0.0);
            let armed = draw_armed(&theme, (300, 220), scale).expect("armed");
            let mut pixels = Vec::new();
            let mut armed = armed;
            let _ = armed.render().draw(|bytes| {
                pixels = bytes.to_vec();
                Ok::<_, ()>(Vec::new())
            });
            sheet.blit(&pixels, rect(17, 17, 306, 226));
            for (x, name) in [(20, "Робота"), (340, "Дуже довга назва групи вікон")] {
                let face =
                    paint_face(&theme, &painter, (name, "3 вікна"), (if x == 20 { 300 } else { 200 }, 220), scale);
                let face = face.expect("face");
                sheet.blit(&face.buf, rect(x, 20, face.w, face.h));
            }
            let field = draw_field(&theme, &painter, (320, 96), scale).expect("field");
            sheet.blit(&field.buf, rect(560, 20, field.w, field.h));
            let (w, h) = ((sheet.w * scale) as u32, (sheet.h * scale) as u32);
            let png = Image::from_bgra(w, h, sheet.buf).expect("image").png().expect("png");
            let file = format!("overview-clusters-{appearance:?}.png").to_lowercase();
            std::fs::write(std::path::Path::new(&dir).join(file), png).expect("write");
        }
    }
}
