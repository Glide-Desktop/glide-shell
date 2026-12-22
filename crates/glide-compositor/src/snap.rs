use std::time::{Duration, Instant};

use smithay::{
    backend::renderer::element::memory::MemoryRenderBuffer,
    utils::{Logical, Point, Rectangle, Size},
};

use crate::config::Color;

pub const EDGE: i32 = 12;
pub const TOP_EDGE: i32 = 6;
const STROKE: f32 = 2.0;
const FILL_ALPHA_MAX: f32 = 0.3;
const RADIUS: f32 = glide_theme::shape::R3;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SnapZone {
    Left,
    Right,
    Maximize,
    Cell(Cell),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Cell {
    pub columns: u8,
    pub rows: u8,
    pub column: u8,
    pub row: u8,
    pub width: u8,
}

impl Cell {
    #[must_use]
    pub const fn quarter(column: u8, row: u8) -> Self {
        Self { columns: 2, rows: 2, column, row, width: 1 }
    }

    #[must_use]
    pub const fn thirds(column: u8, width: u8) -> Self {
        Self { columns: 3, rows: 1, column, row: 0, width }
    }

    pub const NAMED: [(&'static str, Self); 9] = [
        ("tile-top-left", Self::quarter(0, 0)),
        ("tile-top-right", Self::quarter(1, 0)),
        ("tile-bottom-left", Self::quarter(0, 1)),
        ("tile-bottom-right", Self::quarter(1, 1)),
        ("tile-left-third", Self::thirds(0, 1)),
        ("tile-center-third", Self::thirds(1, 1)),
        ("tile-right-third", Self::thirds(2, 1)),
        ("tile-left-two-thirds", Self::thirds(0, 2)),
        ("tile-right-two-thirds", Self::thirds(1, 2)),
    ];

    #[must_use]
    pub fn named(name: &str) -> Option<Self> {
        Self::NAMED.iter().find(|(known, _)| *known == name).map(|(_, cell)| *cell)
    }

    fn rect(self, area: Rectangle<i32, Logical>) -> Rectangle<i32, Logical> {
        let cut = |start: i32, len: i32, at: u8, of: u8| start + len * i32::from(at) / i32::from(of.max(1));
        let x = |at| cut(area.loc.x, area.size.w, at, self.columns);
        let y = |at| cut(area.loc.y, area.size.h, at, self.rows);
        let (left, top) = (x(self.column), y(self.row));
        Rectangle::new(
            Point::from((left, top)),
            Size::from((x(self.column + self.width) - left, y(self.row + 1) - top)),
        )
    }
}

#[must_use]
pub fn grid_zone(pointer: Point<f64, Logical>, area: Rectangle<i32, Logical>, columns: u8, rows: u8) -> SnapZone {
    let (columns, rows) = (columns.max(1), rows.max(1));
    let index = |at: f64, start: i32, len: i32, count: u8| {
        let share = (at - f64::from(start)) / f64::from(len.max(1));
        (share * f64::from(count)).floor().clamp(0.0, f64::from(count - 1)) as u8
    };
    SnapZone::Cell(Cell {
        columns,
        rows,
        column: index(pointer.x, area.loc.x, area.size.w, columns),
        row: index(pointer.y, area.loc.y, area.size.h, rows),
        width: 1,
    })
}

const CORNER_SHARE: f64 = 0.2;

#[must_use]
pub fn zone_at(pointer: Point<f64, Logical>, work_area: Rectangle<i32, Logical>) -> Option<SnapZone> {
    let left = f64::from(work_area.loc.x);
    let right = f64::from(work_area.loc.x + work_area.size.w);
    let top = f64::from(work_area.loc.y);
    let bottom = f64::from(work_area.loc.y + work_area.size.h);
    if pointer.y > bottom {
        return None;
    }
    if pointer.y <= top + f64::from(TOP_EDGE) {
        return Some(SnapZone::Maximize);
    }
    let (column, half) = if pointer.x <= left + f64::from(EDGE) {
        (0, SnapZone::Left)
    } else if pointer.x >= right - f64::from(EDGE) {
        (1, SnapZone::Right)
    } else {
        return None;
    };
    let corner = (bottom - top) * CORNER_SHARE;
    Some(if pointer.y <= top + corner {
        SnapZone::Cell(Cell::quarter(column, 0))
    } else if pointer.y >= bottom - corner {
        SnapZone::Cell(Cell::quarter(column, 1))
    } else {
        half
    })
}

#[must_use]
pub fn zone_at_on(
    pointer: Point<f64, Logical>, work_area: Rectangle<i32, Logical>, output: Rectangle<i32, Logical>,
    outputs: &[Rectangle<i32, Logical>],
) -> Option<SnapZone> {
    let zone = zone_at(pointer, work_area)?;
    (!edge_is_shared(zone, pointer, output, outputs)).then_some(zone)
}

fn edge_is_shared(
    zone: SnapZone, pointer: Point<f64, Logical>, output: Rectangle<i32, Logical>, outputs: &[Rectangle<i32, Logical>],
) -> bool {
    let spans = |start: i32, len: i32, at: f64| f64::from(start) <= at && at < f64::from(start + len);
    let zone = match zone {
        SnapZone::Cell(cell) if cell.column == 0 => SnapZone::Left,
        SnapZone::Cell(_) => SnapZone::Right,
        edge => edge,
    };
    outputs.iter().filter(|other| **other != output).any(|other| match zone {
        SnapZone::Cell(_) => false,
        SnapZone::Left => other.loc.x + other.size.w == output.loc.x && spans(other.loc.y, other.size.h, pointer.y),
        SnapZone::Right => other.loc.x == output.loc.x + output.size.w && spans(other.loc.y, other.size.h, pointer.y),
        SnapZone::Maximize => other.loc.y + other.size.h == output.loc.y && spans(other.loc.x, other.size.w, pointer.x),
    })
}

pub const DWELL: Duration = Duration::from_millis(150);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Dwell {
    Idle,
    Started,
    Pending,
    Armed(SnapZone),
}

#[derive(Debug, Default)]
pub struct EdgeDwell {
    pending: Option<(SnapZone, Instant)>,
    pointer: Option<Point<f64, Logical>>,
}

impl EdgeDwell {
    pub fn update(&mut self, zone: Option<SnapZone>, pointer: Point<f64, Logical>, now: Instant) -> Dwell {
        self.pointer = Some(pointer);
        let Some(zone) = zone else {
            self.pending = None;
            return Dwell::Idle;
        };
        match self.pending {
            Some((pending, since)) if pending == zone => {
                if now.saturating_duration_since(since) >= DWELL {
                    Dwell::Armed(zone)
                } else {
                    Dwell::Pending
                }
            }
            _ => {
                self.pending = Some((zone, now));
                Dwell::Started
            }
        }
    }

    pub fn reset(&mut self) {
        self.pending = None;
        self.pointer = None;
    }

    #[must_use]
    pub const fn pointer(&self) -> Option<Point<f64, Logical>> {
        self.pointer
    }
}

pub const HOT_CORNER: f64 = 2.0;

#[must_use]
pub fn in_hot_corner(pointer: Point<f64, Logical>, outputs: &[Rectangle<i32, Logical>]) -> bool {
    let covered = |x: i32, y: i32| outputs.iter().any(|o| o.contains((x, y)));
    outputs.iter().any(|o| {
        let dx = pointer.x - f64::from(o.loc.x);
        let dy = pointer.y - f64::from(o.loc.y);
        (0.0..HOT_CORNER).contains(&dx)
            && (0.0..HOT_CORNER).contains(&dy)
            && !covered(o.loc.x - 1, o.loc.y)
            && !covered(o.loc.x, o.loc.y - 1)
    })
}

#[derive(Debug, Default)]
pub struct HotCorner {
    inside: bool,
}

impl HotCorner {
    pub fn update(&mut self, pointer: Point<f64, Logical>, outputs: &[Rectangle<i32, Logical>]) -> bool {
        let inside = in_hot_corner(pointer, outputs);
        let entered = inside && !self.inside;
        self.inside = inside;
        entered
    }
}

#[must_use]
pub fn zone_rect(zone: SnapZone, work_area: Rectangle<i32, Logical>) -> Rectangle<i32, Logical> {
    let half = work_area.size.w / 2;
    match zone {
        SnapZone::Maximize => work_area,
        SnapZone::Cell(cell) => cell.rect(work_area),
        SnapZone::Left => Rectangle::new(work_area.loc, Size::from((half, work_area.size.h))),
        SnapZone::Right => Rectangle::new(
            Point::from((work_area.loc.x + half, work_area.loc.y)),
            Size::from((work_area.size.w - half, work_area.size.h)),
        ),
    }
}

#[derive(Debug)]
pub struct SnapPreview {
    pub zone: SnapZone,
    pub rect: Rectangle<i32, Logical>,
    reveal: glide_ui::Reveal,
    from: Rectangle<i32, Logical>,
    glide: glide_ui::Tween,
    buffer: Option<((i32, Color, Color), MemoryRenderBuffer)>,
}

impl SnapPreview {
    #[must_use]
    pub fn new(zone: SnapZone, rect: Rectangle<i32, Logical>) -> Self {
        let mut reveal = glide_ui::Reveal::closed().with_ease(glide_theme::motion::ease_out);
        reveal.open(glide_theme::motion::t2());
        Self { zone, rect, reveal, from: rect, glide: glide_ui::Tween::at(1.0), buffer: None }
    }

    pub fn retarget(&mut self, zone: SnapZone, rect: Rectangle<i32, Logical>) {
        if self.rect != rect {
            self.from = self.shown();
            self.glide = glide_ui::Tween::at(0.0);
            self.glide.retarget(1.0, glide_theme::motion::t2(), glide_theme::motion::ease_out);
        }
        if self.rect.size != rect.size {
            self.buffer = None;
        }
        self.zone = zone;
        self.rect = rect;
        self.reveal.open(glide_theme::motion::t2());
    }

    #[must_use]
    pub fn shown(&self) -> Rectangle<i32, Logical> {
        let t = self.glide.value(glide_theme::motion::t2(), glide_theme::motion::ease_out);
        let mix = |from: i32, to: i32| (f64::from(from) + (f64::from(to) - f64::from(from)) * t).round() as i32;
        Rectangle::new(
            Point::from((mix(self.from.loc.x, self.rect.loc.x), mix(self.from.loc.y, self.rect.loc.y))),
            Size::from((
                mix(self.from.size.w, self.rect.size.w).max(1),
                mix(self.from.size.h, self.rect.size.h).max(1),
            )),
        )
    }

    pub fn dismiss(&mut self) {
        self.reveal.close(glide_theme::motion::t2());
    }

    #[must_use]
    pub const fn is_armed(&self) -> bool {
        self.reveal.is_open()
    }

    #[must_use]
    pub fn is_visible(&self) -> bool {
        self.reveal.is_visible(glide_theme::motion::t2())
    }

    #[must_use]
    pub fn is_animating(&self) -> bool {
        self.reveal.is_animating(glide_theme::motion::t2()) || self.glide.is_animating(glide_theme::motion::t2())
    }

    #[must_use]
    pub fn alpha(&self) -> f32 {
        let progress = self.reveal.value(glide_theme::motion::t2());
        ((progress / 0.4).min(1.0)).clamp(0.0, 1.0) as f32
    }

    pub fn buffer(&mut self, fill: Color, stroke: Color, scale: i32) -> Option<&MemoryRenderBuffer> {
        let key = (scale, translucent(fill), stroke);
        if self.buffer.as_ref().is_none_or(|(cached, _)| *cached != key) {
            let buffer = draw(self.rect.size, key.1, stroke, scale)?;
            self.buffer = Some((key, buffer));
        }
        self.buffer.as_ref().map(|(_, buffer)| buffer)
    }
}

#[must_use]
fn translucent(fill: Color) -> Color {
    let [r, g, b, a] = fill.0;
    Color([r, g, b, a.min(FILL_ALPHA_MAX)])
}

fn draw(size: Size<i32, Logical>, fill: Color, stroke: Color, scale: i32) -> Option<MemoryRenderBuffer> {
    let mut c = crate::raster::Canvas::new(size.w, size.h, scale.max(1))?;
    c.panel(fill, RADIUS);
    c.stroke(c.full(), STROKE, RADIUS, stroke);
    Some(c.finish())
}

#[cfg(test)]
mod tests {
    use super::*;

    use crate::raster::rect;

    fn area() -> Rectangle<i32, Logical> {
        rect(0, 34, 1920, 1046)
    }

    #[test]
    fn the_hot_corner_fires_once_per_entry_into_the_top_left_corner() {
        let outputs = [rect(0, 0, 1920, 1080)];
        let mut corner = HotCorner::default();
        assert!(!corner.update(Point::from((400.0, 300.0)), &outputs));
        assert!(corner.update(Point::from((0.0, 0.0)), &outputs));
        assert!(
            !corner.update(Point::from((1.0, 0.5)), &outputs),
            "staying in the corner must not toggle the overview again"
        );
        assert!(!corner.update(Point::from((40.0, 40.0)), &outputs));
        assert!(corner.update(Point::from((0.0, 1.0)), &outputs));
    }

    #[test]
    fn a_retargeted_preview_glides_from_where_it_was() {
        let mut preview = SnapPreview::new(SnapZone::Left, rect(0, 34, 960, 1046));
        assert_eq!(preview.shown(), rect(0, 34, 960, 1046));
        preview.retarget(SnapZone::Right, rect(960, 34, 960, 1046));
        assert_eq!(preview.rect, rect(960, 34, 960, 1046));
        if !glide_theme::motion::is_disabled() {
            assert_eq!(preview.shown().loc.x, 0, "it starts at the old zone");
            assert!(preview.is_animating());
        }
    }

    #[test]
    fn a_corner_shared_with_a_neighbouring_output_is_not_hot() {
        let outputs = [rect(0, 0, 1920, 1080), rect(1920, 0, 1920, 1080)];
        assert!(in_hot_corner(Point::from((0.0, 0.0)), &outputs));
        assert!(
            !in_hot_corner(Point::from((1920.0, 0.0)), &outputs),
            "the pointer crosses into the right output here, it is not a screen corner"
        );
    }

    #[test]
    fn the_edges_map_to_their_zones_and_the_middle_to_none() {
        assert_eq!(zone_at(Point::from((3.0, 500.0)), area()), Some(SnapZone::Left));
        assert_eq!(zone_at(Point::from((1918.0, 500.0)), area()), Some(SnapZone::Right));
        assert_eq!(zone_at(Point::from((900.0, 36.0)), area()), Some(SnapZone::Maximize));
        assert_eq!(zone_at(Point::from((900.0, 500.0)), area()), None);
    }

    #[test]
    fn the_topbar_strip_above_the_work_area_arms_maximize() {
        for pointer in [(900.0, 0.0), (3.0, 10.0), (1919.0, 33.0)] {
            assert_eq!(
                zone_at(Point::from(pointer), area()),
                Some(SnapZone::Maximize),
                "the pointer is pinned at the output's top edge, which the topbar covers"
            );
        }
    }

    #[test]
    fn the_top_edge_wins_over_the_side_edges() {
        assert_eq!(zone_at(Point::from((2.0, 35.0)), area()), Some(SnapZone::Maximize));
    }

    #[test]
    fn a_dismissed_preview_stays_visible_while_it_fades_but_is_no_longer_armed() {
        let mut preview = SnapPreview::new(SnapZone::Left, zone_rect(SnapZone::Left, area()));
        assert!(preview.is_armed());
        preview.retarget(SnapZone::Right, zone_rect(SnapZone::Right, area()));
        assert_eq!(preview.zone, SnapZone::Right);
        assert!(preview.is_armed(), "retargeting keeps the preview armed");
        preview.dismiss();
        assert!(!preview.is_armed());
        assert!(
            preview.is_visible() || glide_theme::motion::t2().is_zero(),
            "the fade-out keeps drawing until it settles"
        );
    }

    #[test]
    fn the_preview_fill_stays_translucent_even_for_an_opaque_token() {
        let opaque = Color([0.2, 0.4, 0.9, 1.0]);
        let fill = translucent(opaque);
        assert!(fill.0[3] <= FILL_ALPHA_MAX);
        assert_eq!(fill.0[..3], opaque.0[..3]);
        let soft = Color([0.2, 0.4, 0.9, 0.12]);
        assert_eq!(translucent(soft), soft);
    }

    #[test]
    fn an_edge_shared_with_a_neighbouring_output_never_arms_a_half() {
        let left_output = rect(0, 0, 1920, 1080);
        let right_output = rect(1920, 0, 1920, 1080);
        let outputs = [left_output, right_output];
        let left_area = area();
        let right_area = rect(1920, 34, 1920, 1046);

        assert_eq!(
            zone_at_on(Point::from((1918.0, 500.0)), left_area, left_output, &outputs),
            None,
            "the right edge of the left monitor leads onto the right monitor"
        );
        assert_eq!(
            zone_at_on(Point::from((1921.0, 500.0)), right_area, right_output, &outputs),
            None,
            "the left edge of the right monitor leads back onto the left one"
        );
        assert_eq!(
            zone_at_on(Point::from((3.0, 500.0)), left_area, left_output, &outputs),
            Some(SnapZone::Left),
            "the outer edge still snaps"
        );
        assert_eq!(zone_at_on(Point::from((3838.0, 500.0)), right_area, right_output, &outputs), Some(SnapZone::Right));
    }

    #[test]
    fn a_shared_edge_only_suppresses_where_the_neighbour_actually_is() {
        let tall = rect(0, 0, 1920, 1080);
        let short = rect(1920, 0, 1280, 500);
        let outputs = [tall, short];
        assert_eq!(zone_at_on(Point::from((1918.0, 300.0)), area(), tall, &outputs), None);
        assert_eq!(
            zone_at_on(Point::from((1918.0, 800.0)), area(), tall, &outputs),
            Some(SnapZone::Right),
            "below the short neighbour the edge is a wall again"
        );
    }

    #[test]
    fn an_output_stacked_above_suppresses_the_maximize_strip() {
        let lower = rect(0, 1080, 1920, 1080);
        let upper = rect(0, 0, 1920, 1080);
        let lower_area = rect(0, 1114, 1920, 1046);
        assert_eq!(zone_at_on(Point::from((900.0, 1081.0)), lower_area, lower, &[upper, lower]), None);
        assert_eq!(zone_at_on(Point::from((900.0, 1081.0)), lower_area, lower, &[lower]), Some(SnapZone::Maximize));
    }

    #[test]
    fn a_zone_arms_only_after_the_pointer_dwells() {
        let start = Instant::now();
        let at = Point::from((3.0, 500.0));
        let mut dwell = EdgeDwell::default();

        assert_eq!(dwell.update(Some(SnapZone::Left), at, start), Dwell::Started);
        assert_eq!(dwell.update(Some(SnapZone::Left), at, start + DWELL / 2), Dwell::Pending);
        assert_eq!(dwell.update(Some(SnapZone::Left), at, start + DWELL), Dwell::Armed(SnapZone::Left));
        assert_eq!(dwell.pointer(), Some(at));
    }

    #[test]
    fn leaving_or_switching_the_edge_restarts_the_dwell() {
        let start = Instant::now();
        let at = Point::from((3.0, 500.0));
        let mut dwell = EdgeDwell::default();

        dwell.update(Some(SnapZone::Left), at, start);
        assert_eq!(dwell.update(None, at, start + DWELL / 2), Dwell::Idle);
        assert_eq!(
            dwell.update(Some(SnapZone::Left), at, start + DWELL),
            Dwell::Started,
            "a pass through the middle forgets the earlier dwell"
        );
        assert_eq!(dwell.update(Some(SnapZone::Maximize), at, start + DWELL * 3), Dwell::Started);
        dwell.reset();
        assert_eq!(dwell.pointer(), None);
    }

    #[test]
    fn the_dwell_is_long_enough_to_cross_an_edge_but_short_enough_to_feel_instant() {
        assert!(DWELL >= Duration::from_millis(100));
        assert!(DWELL <= Duration::from_millis(250));
    }

    #[test]
    fn the_ends_of_a_side_edge_take_quarters() {
        let at = |x: f64, y: f64| zone_at(Point::from((x, y)), area());
        assert_eq!(at(3.0, 60.0), Some(SnapZone::Cell(Cell::quarter(0, 0))));
        assert_eq!(at(1918.0, 1070.0), Some(SnapZone::Cell(Cell::quarter(1, 1))));
        assert_eq!(at(900.0, 1070.0), None);
    }

    #[test]
    fn cells_cover_the_work_area_without_gaps() {
        let odd = rect(7, 34, 1366, 733);
        let thirds: Vec<_> = (0..3).map(|column| zone_rect(SnapZone::Cell(Cell::thirds(column, 1)), odd)).collect();
        assert_eq!(thirds.iter().map(|third| third.size.w).sum::<i32>(), odd.size.w);
        assert!(thirds.windows(2).all(|pair| pair[0].loc.x + pair[0].size.w == pair[1].loc.x));
        let wide = zone_rect(SnapZone::Cell(Cell::thirds(1, 2)), odd);
        assert_eq!((wide.loc.x, wide.size.w), (thirds[1].loc.x, thirds[1].size.w + thirds[2].size.w));
        let low = zone_rect(SnapZone::Cell(Cell::quarter(0, 1)), odd);
        assert_eq!(low.loc.y + low.size.h, odd.loc.y + odd.size.h);
    }

    #[test]
    fn a_grid_takes_the_cell_under_the_pointer() {
        let cell = |x: f64, y: f64| match grid_zone(Point::from((x, y)), area(), 3, 2) {
            SnapZone::Cell(cell) => (cell.column, cell.row),
            other => panic!("{other:?}"),
        };
        assert_eq!(cell(100.0, 100.0), (0, 0));
        assert_eq!(cell(960.0, 900.0), (1, 1));
        assert_eq!(cell(5000.0, -20.0), (2, 0), "a pointer outside the work area takes the nearest cell");
    }

    #[test]
    fn halves_tile_the_work_area_exactly() {
        let left = zone_rect(SnapZone::Left, area());
        let right = zone_rect(SnapZone::Right, area());
        assert_eq!(left.loc, area().loc);
        assert_eq!(left.size.w + right.size.w, area().size.w);
        assert_eq!(right.loc.x, left.loc.x + left.size.w);
        assert_eq!(zone_rect(SnapZone::Maximize, area()), area());
    }
}
