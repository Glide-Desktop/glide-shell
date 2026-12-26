use std::collections::{HashMap, HashSet};

use glide_shell::raster::{Rect, rect};
use smithay::utils::{Logical, Point, Rectangle, Size};

use crate::grid::{Area, multi_window_canvas, multi_window_slots};

pub const HEADER_H: i32 = 42;
pub const TILE_W: i32 = 144;
pub const TILE_H: i32 = 90;
pub const TILE_GAP: i32 = 12;
pub const GROUP_GAP: i32 = 28;
pub const HEAD_H: i32 = 18;
pub const LABEL_H: i32 = 18;
pub const SHELF_H: i32 = 152;
pub const SHELF_PAD: i32 = 64;
pub const BAR_W: i32 = 622;
pub const BAR_H: i32 = 64;
pub const RULES: [i32; 2] = [187, 304];
const BAR_BOTTOM: i32 = 32;
const HEADER_TOP: i32 = 52;
const FRAME_TOP: i32 = 112;
const HEADER_MIN_W: i32 = 762;
const BELOW_FRAME: i32 = 312;
const SHELF_BELOW: i32 = 38;
const TILES_TOP: i32 = 32;
const PAGE_GAP: f64 = 48.0;
const FRAME_SHARE: (i32, i32) = (762, 1440);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct App {
    pub id: String,
    pub name: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    pub id: u64,
    pub title: String,
    pub app: Option<String>,
    pub frame: Rect,
    pub minimized: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Screen {
    pub name: String,
    pub label: String,
    pub size: Size<i32, Logical>,
    pub scale: f64,
    pub desks: Vec<Vec<Entry>>,
    pub active: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Source {
    Screen,
    Window,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Control {
    Source(Source),
    Cursor,
    Cancel,
    Start,
    Monitor(usize),
    Desk(usize, usize),
    Window(u64),
    Tile(u64),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Request {
    pub source: Source,
    pub screen: String,
    pub windows: Vec<u64>,
    pub cursor: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    Nothing,
    Redraw,
    Cancel,
    Start(Request),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Group {
    pub screen: usize,
    pub desk: usize,
    pub x: i32,
    pub width: i32,
    pub tiles: Vec<(u64, i32)>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Stage {
    pub header: Rect,
    pub frame: Rect,
    pub shelf: Rect,
    pub bar: Rect,
}

impl Stage {
    #[must_use]
    pub fn new(size: Size<i32, Logical>) -> Self {
        let width = size.w * FRAME_SHARE.0 / FRAME_SHARE.1;
        let room = (size.h - FRAME_TOP - BELOW_FRAME).max(1);
        let height = room.min(width * 10 / 16);
        let shift = (room - height) / 2;
        let header_w = width.max(HEADER_MIN_W.min(size.w - 2 * BAR_BOTTOM));
        let frame = rect((size.w - width) / 2, FRAME_TOP + shift, width, height);
        Self {
            header: rect((size.w - header_w) / 2, HEADER_TOP + shift, header_w, HEADER_H),
            frame,
            shelf: rect(0, frame.loc.y + height + SHELF_BELOW, size.w, SHELF_H),
            bar: rect((size.w - BAR_W) / 2, size.h - BAR_BOTTOM - BAR_H, BAR_W, BAR_H),
        }
    }

    #[must_use]
    pub fn page_step(&self) -> f64 {
        f64::from(self.frame.size.w) + PAGE_GAP
    }

    fn fit(&self, (w, h): (f64, f64)) -> Area {
        let frame = self.frame.to_f64();
        let k = (frame.size.w / w.max(1.0)).min(frame.size.h / h.max(1.0));
        let size = Size::from(((w * k).round(), (h * k).round()));
        let corner = Point::from((((frame.size.w - size.w) / 2.0).floor(), ((frame.size.h - size.h) / 2.0).floor()));
        Rectangle::new(frame.loc + corner, size)
    }
}

#[must_use]
pub fn scaled(inner: Rect, outer: Size<i32, Logical>, onto: Area) -> Area {
    let (x, y) = (onto.size.w / f64::from(outer.w.max(1)), onto.size.h / f64::from(outer.h.max(1)));
    let inner = inner.to_f64();
    Rectangle::new(
        onto.loc + Point::from((inner.loc.x * x, inner.loc.y * y)),
        Size::from((inner.size.w * x, inner.size.h * y)),
    )
}

#[must_use]
pub const fn bar_items() -> [(Control, i32, i32); 5] {
    [
        (Control::Source(Source::Screen), 9, 84),
        (Control::Source(Source::Window), 95, 84),
        (Control::Cursor, 196, 100),
        (Control::Cancel, 313, 114),
        (Control::Start, 435, 175),
    ]
}

#[must_use]
pub fn bar_item_rect(control: Control, x: i32, width: i32) -> Rect {
    let height = if matches!(control, Control::Cancel | Control::Start) { 42 } else { 48 };
    rect(x, (BAR_H - height) / 2, width, height)
}

#[derive(Debug, Clone)]
pub struct Picker {
    pub app: Option<App>,
    pub source: Source,
    pub cursor: bool,
    pub focus: Option<Control>,
    pub hovered: Option<Control>,
    screens: Vec<Screen>,
    home: String,
    screen: usize,
    desks: HashMap<String, usize>,
    hidden: HashSet<u64>,
    chosen: Vec<u64>,
    scroll: i32,
}

impl Picker {
    #[must_use]
    pub fn new(app: Option<App>, screens: Vec<Screen>, screen: usize, cursor: bool) -> Self {
        let screen = screen.min(screens.len().saturating_sub(1));
        Self {
            app,
            source: Source::Screen,
            cursor,
            focus: None,
            hovered: None,
            home: screens.get(screen).map(|screen| screen.name.clone()).unwrap_or_default(),
            screen,
            screens,
            desks: HashMap::new(),
            hidden: HashSet::new(),
            chosen: Vec::new(),
            scroll: 0,
        }
    }

    pub fn set_screens(&mut self, screens: Vec<Screen>, area: Rect) {
        let name = self.screens.get(self.screen).map(|screen| screen.name.clone());
        self.screen = screens.iter().position(|screen| Some(&screen.name) == name.as_ref()).unwrap_or(0);
        self.screens = screens;
        let alive: HashSet<u64> = self.everything().map(|entry| entry.id).collect();
        self.chosen.retain(|id| alive.contains(id));
        let gone = |control: &Control| match control {
            Control::Tile(id) | Control::Window(id) => !alive.contains(id),
            Control::Monitor(_) | Control::Desk(..) => true,
            _ => false,
        };
        self.focus = self.focus.filter(|focus| !gone(focus));
        self.hovered = None;
        self.scroll = self.scroll.min(Self::most_scroll(&self.groups(), area.size.w));
    }

    #[must_use]
    pub fn screens(&self) -> &[Screen] {
        &self.screens
    }

    #[must_use]
    pub const fn screen(&self) -> usize {
        self.screen
    }

    #[must_use]
    pub fn hidden(&self) -> &HashSet<u64> {
        &self.hidden
    }

    #[must_use]
    pub fn desk(&self, screen: usize) -> usize {
        self.screens.get(screen).map_or(0, |screen| {
            self.desks.get(&screen.name).copied().filter(|desk| *desk < screen.desks.len()).unwrap_or(screen.active)
        })
    }

    #[must_use]
    pub fn shows_home(&self) -> bool {
        self.source == Source::Screen
            && self
                .screens
                .get(self.screen)
                .is_some_and(|screen| screen.name == self.home && self.desk(self.screen) == screen.active)
    }

    fn everything(&self) -> impl Iterator<Item = &Entry> {
        self.screens.iter().flat_map(|screen| screen.desks.iter().flatten())
    }

    #[must_use]
    pub fn entry(&self, id: u64) -> Option<&Entry> {
        self.everything().find(|entry| entry.id == id)
    }

    #[must_use]
    pub fn marked(&self, id: u64) -> bool {
        match self.source {
            Source::Screen => self.hidden.contains(&id),
            Source::Window => self.chosen.contains(&id),
        }
    }

    #[must_use]
    pub fn counts(&self) -> (usize, usize) {
        let offered: Vec<u64> = self.groups().iter().flat_map(|group| group.tiles.iter().map(|tile| tile.0)).collect();
        (offered.iter().filter(|id| self.marked(**id)).count(), offered.len())
    }

    #[must_use]
    pub fn can_start(&self) -> bool {
        !self.screens.is_empty() && (self.source == Source::Screen || !self.chosen.is_empty())
    }

    #[must_use]
    pub fn groups(&self) -> Vec<Group> {
        let offered = self.screens.iter().enumerate();
        let mut x = 0;
        offered
            .filter(|(index, _)| self.source == Source::Window || *index == self.screen)
            .flat_map(|(index, screen)| {
                screen.desks.iter().enumerate().map(move |(desk, windows)| (index, desk, windows))
            })
            .filter(|(_, _, windows)| !windows.is_empty())
            .map(|(screen, desk, windows)| {
                let mut ids: Vec<u64> = windows.iter().map(|entry| entry.id).collect();
                ids.sort_unstable();
                let start = x;
                let tiles = ids
                    .into_iter()
                    .map(|id| {
                        let tile = (id, x);
                        x += TILE_W + TILE_GAP;
                        tile
                    })
                    .collect();
                let width = x - TILE_GAP - start;
                x += GROUP_GAP - TILE_GAP;
                Group { screen, desk, x: start, width, tiles }
            })
            .collect()
    }

    fn most_scroll(groups: &[Group], width: i32) -> i32 {
        let content = groups.last().map_or(0, |group| group.x + group.width);
        (content + SHELF_PAD * 2 - width).max(0)
    }

    #[must_use]
    pub fn shelf_start(&self, groups: &[Group], width: i32) -> i32 {
        let content = groups.last().map_or(0, |group| group.x + group.width);
        if Self::most_scroll(groups, width) > 0 { SHELF_PAD } else { (width - content) / 2 }
    }

    #[must_use]
    pub fn overflows(groups: &[Group], width: i32) -> bool {
        Self::most_scroll(groups, width) > 0
    }

    #[must_use]
    pub fn scroll(&self) -> i32 {
        self.scroll
    }

    #[must_use]
    pub fn page(&self, stage: &Stage, index: usize, at: f64) -> Area {
        let size = self.screens.get(index).map_or((1.0, 1.0), |screen| screen.size.to_f64().into());
        let mut page = stage.fit(size);
        page.loc.x += (index as f64 - at) * stage.page_step();
        page
    }

    #[must_use]
    pub fn stream(&self, stage: &Stage) -> (Area, Vec<(u64, Area)>) {
        let chosen: Vec<&Entry> = self.chosen.iter().filter_map(|id| self.entry(*id)).collect();
        let Some(screen) = self.request_screen().filter(|_| !chosen.is_empty()) else {
            return (stage.frame.to_f64(), Vec::new());
        };
        let pixels = |side: i32| (f64::from(side.max(1)) * screen.scale).ceil() as u32;
        let sizes: Vec<(u32, u32)> =
            chosen.iter().map(|entry| (pixels(entry.frame.size.w), pixels(entry.frame.size.h))).collect();
        let canvas = multi_window_canvas(&sizes, (pixels(screen.size.w) * 2, pixels(screen.size.h) * 2));
        let frame = stage.fit((f64::from(canvas.0), f64::from(canvas.1)));
        let k = (frame.size.w / f64::from(canvas.0.max(1)), frame.size.h / f64::from(canvas.1.max(1)));
        let place = |slot: Area| Rectangle::new(slot.loc.upscale(k), slot.size.upscale(k));
        let slots = multi_window_slots(canvas, &sizes).into_iter().map(place);
        (frame, chosen.iter().map(|entry| entry.id).zip(slots).collect())
    }

    fn request_screen(&self) -> Option<&Screen> {
        let first = self.chosen.first().filter(|_| self.source == Source::Window);
        let owner = first.and_then(|id| {
            self.screens.iter().find(|screen| screen.desks.iter().flatten().any(|entry| entry.id == *id))
        });
        owner.or_else(|| self.screens.get(self.screen))
    }

    #[must_use]
    pub fn control_at(&self, area: Rect, pos: Point<f64, Logical>) -> Option<Control> {
        let stage = Stage::new(area.size);
        let local = pos - area.loc.to_f64();
        if !Rectangle::from_size(area.size.to_f64()).contains(local) {
            return None;
        }
        if stage.bar.to_f64().contains(local) {
            let inside = local - stage.bar.loc.to_f64();
            return bar_items()
                .into_iter()
                .find(|(control, x, width)| bar_item_rect(*control, *x, *width).to_f64().contains(inside))
                .map(|(control, ..)| control);
        }
        if stage.shelf.to_f64().contains(local) {
            let groups = self.groups();
            let start = self.shelf_start(&groups, area.size.w) - self.scroll;
            let inside = local - stage.shelf.loc.to_f64() - Point::from((f64::from(start), 0.0));
            let tile = |x: i32| rect(x, TILES_TOP, TILE_W, TILE_H + LABEL_H + 6).to_f64();
            return groups.iter().find_map(|group| {
                if self.source == Source::Screen && rect(group.x, 0, group.width, TILES_TOP).to_f64().contains(inside) {
                    return Some(Control::Desk(group.screen, group.desk));
                }
                group.tiles.iter().find(|(_, x)| tile(*x).contains(inside)).map(|(id, _)| Control::Tile(*id))
            });
        }
        if self.source == Source::Window {
            let (frame, slots) = self.stream(&stage);
            let inside = local - frame.loc;
            return slots.iter().find(|(_, slot)| slot.contains(inside)).map(|(id, _)| Control::Window(*id));
        }
        let hit =
            (0..self.screens.len()).find(|index| self.page(&stage, *index, self.screen as f64).contains(local))?;
        if hit != self.screen {
            return Some(Control::Monitor(hit));
        }
        let (screen, page) = (&self.screens[hit], self.page(&stage, hit, hit as f64));
        let windows = screen.desks.get(self.desk(hit))?.iter().rev().filter(|entry| !entry.minimized);
        windows
            .into_iter()
            .find(|entry| scaled(entry.frame, screen.size, page).contains(local))
            .map(|entry| Control::Window(entry.id))
    }

    pub fn hover(&mut self, area: Rect, pos: Point<f64, Logical>) -> bool {
        let hovered = self.control_at(area, pos);
        std::mem::replace(&mut self.hovered, hovered) != hovered
    }

    pub fn press(&mut self, area: Rect, pos: Point<f64, Logical>) -> Outcome {
        self.focus = None;
        let outcome = self.control_at(area, pos).map_or(Outcome::Nothing, |control| self.activate(control));
        self.hover(area, pos);
        outcome
    }

    pub fn activate(&mut self, control: Control) -> Outcome {
        match control {
            Control::Source(source) => {
                self.source = source;
                self.scroll = 0;
            }
            Control::Monitor(index) => {
                if index < self.screens.len() {
                    self.screen = index;
                    self.scroll = 0;
                }
            }
            Control::Desk(screen, desk) => self.show_desk(screen, desk),
            Control::Window(id) | Control::Tile(id) => self.toggle(id),
            Control::Cursor => self.cursor = !self.cursor,
            Control::Cancel => return Outcome::Cancel,
            Control::Start => return self.start(),
        }
        Outcome::Redraw
    }

    fn show_desk(&mut self, screen: usize, desk: usize) {
        if let Some(screen) = self.screens.get(screen) {
            self.desks.insert(screen.name.clone(), desk);
        }
    }

    fn toggle(&mut self, id: u64) {
        match self.source {
            Source::Screen => {
                if !self.hidden.remove(&id) {
                    self.hidden.insert(id);
                }
                let home = self.groups().into_iter().find(|group| group.tiles.iter().any(|tile| tile.0 == id));
                if let Some(group) = home {
                    self.show_desk(group.screen, group.desk);
                }
            }
            Source::Window => {
                if let Some(at) = self.chosen.iter().position(|chosen| *chosen == id) {
                    self.chosen.remove(at);
                } else {
                    self.chosen.push(id);
                }
            }
        }
    }

    #[must_use]
    pub fn start(&self) -> Outcome {
        let Some(screen) = self.request_screen().filter(|_| self.can_start()) else {
            return Outcome::Nothing;
        };
        let windows = match self.source {
            Source::Screen => {
                let mut hidden: Vec<u64> = self.hidden.iter().copied().collect();
                hidden.sort_unstable();
                hidden
            }
            Source::Window => self.chosen.clone(),
        };
        Outcome::Start(Request { source: self.source, screen: screen.name.clone(), windows, cursor: self.cursor })
    }

    #[must_use]
    pub fn confirm(&self) -> Outcome {
        if self.focus == Some(Control::Cancel) { Outcome::Cancel } else { self.start() }
    }

    pub fn activate_focused(&mut self) -> Outcome {
        self.focus.map_or(Outcome::Nothing, |control| self.activate(control))
    }

    pub fn step(&mut self, area: Rect, delta: i32) -> Outcome {
        let groups = self.groups();
        let mut order: Vec<Control> =
            groups.iter().flat_map(|group| group.tiles.iter().map(|tile| Control::Tile(tile.0))).collect();
        if self.source == Source::Screen {
            order.extend((0..self.screens.len()).filter(|index| *index != self.screen).map(Control::Monitor));
        }
        order.extend(bar_items().map(|(control, ..)| control));
        let len = i32::try_from(order.len()).unwrap_or(1);
        let at = self.focus.and_then(|focus| order.iter().position(|control| *control == focus));
        let next = match at {
            Some(at) => (i32::try_from(at).unwrap_or(0) + delta).rem_euclid(len),
            None if delta < 0 => len - 1,
            None => 0,
        };
        self.focus = usize::try_from(next).ok().and_then(|next| order.get(next).copied());
        let focused =
            groups.iter().flat_map(|group| &group.tiles).find(|tile| self.focus == Some(Control::Tile(tile.0)));
        if let Some((_, x)) = focused {
            let most = Self::most_scroll(&groups, area.size.w);
            let shown = (x + TILE_W + SHELF_PAD * 2 - area.size.w).max(0).min(most);
            self.scroll = self.scroll.clamp(shown, (*x).max(shown)).min(most);
        }
        Outcome::Redraw
    }

    pub fn scroll_by(&mut self, area: Rect, steps: i32) -> bool {
        let most = Self::most_scroll(&self.groups(), area.size.w);
        let wanted = self.scroll.saturating_add(steps.saturating_mul(TILE_W + TILE_GAP)).clamp(0, most);
        std::mem::replace(&mut self.scroll, wanted) != wanted
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(id: u64) -> Entry {
        let shift = i32::try_from(id % 10).unwrap_or(0) * 60;
        let frame = rect(40 + shift, 60 + shift, 700, 480);
        Entry { id, title: format!("Window {id}"), app: None, frame, minimized: false }
    }

    fn screen(name: &str, desks: Vec<Vec<Entry>>) -> Screen {
        Screen { name: name.into(), label: name.into(), size: (1920, 1080).into(), scale: 1.0, desks, active: 0 }
    }

    fn picker(windows: u64) -> Picker {
        let first = screen("eDP-1", vec![(1..=windows).map(entry).collect(), vec![entry(50)]]);
        Picker::new(None, vec![first, screen("DP-1", vec![vec![entry(100)]])], 0, true)
    }

    fn area() -> Rect {
        rect(1920, 0, 1920, 1080)
    }

    fn centre(picker: &Picker, control: Control) -> Point<f64, Logical> {
        let stage = Stage::new(area().size);
        let middle = |rect: Area| rect.loc + rect.size.downscale(2.0).to_point();
        let local = match control {
            Control::Tile(id) => {
                let groups = picker.groups();
                let x = groups.iter().flat_map(|group| &group.tiles).find(|tile| tile.0 == id).expect("on the shelf").1;
                let x = x + picker.shelf_start(&groups, area().size.w) - picker.scroll();
                middle(rect(x, stage.shelf.loc.y + TILES_TOP, TILE_W, TILE_H).to_f64())
            }
            Control::Monitor(index) => {
                let page = picker.page(&stage, index, picker.screen() as f64);
                let seen = page.intersection(Rectangle::from_size(area().size.to_f64())).expect("it peeks in");
                middle(seen)
            }
            _ => {
                let (_, x, width) = bar_items().into_iter().find(|item| item.0 == control).expect("on the bar");
                middle(bar_item_rect(control, x, width).to_f64()) + stage.bar.loc.to_f64()
            }
        };
        local + area().loc.to_f64()
    }

    fn click(picker: &mut Picker, control: Control) -> Outcome {
        let pos = centre(picker, control);
        assert_eq!(picker.control_at(area(), pos), Some(control));
        picker.press(area(), pos)
    }

    #[test]
    fn a_whole_screen_leaves_out_the_windows_that_were_marked() {
        let mut picker = picker(3);
        assert_eq!(click(&mut picker, Control::Tile(2)), Outcome::Redraw);
        assert_eq!(click(&mut picker, Control::Tile(3)), Outcome::Redraw);
        assert_eq!(click(&mut picker, Control::Tile(3)), Outcome::Redraw, "a second click shows it again");
        assert_eq!(picker.counts(), (1, 4));
        let wanted = Request { source: Source::Screen, screen: "eDP-1".into(), windows: vec![2], cursor: true };
        assert_eq!(click(&mut picker, Control::Start), Outcome::Start(wanted));
    }

    #[test]
    fn a_click_in_the_frame_marks_the_topmost_window_there_even_when_it_is_already_hidden() {
        let mut picker = picker(2);
        let stage = Stage::new(area().size);
        let page = picker.page(&stage, 0, 0.0);
        let at = |x: i32, y: i32| scaled(rect(x, y, 0, 0), (1920, 1080).into(), page).loc + area().loc.to_f64();
        picker.press(area(), at(400, 300));
        assert!(picker.marked(2) && !picker.marked(1), "the later window lies on top");
        picker.press(area(), at(400, 300));
        assert!(!picker.marked(2));
        picker.press(area(), at(110, 130));
        assert!(picker.marked(1));
        assert_eq!(picker.press(area(), at(1800, 1000)), Outcome::Nothing, "the empty desktop does nothing");
    }

    #[test]
    fn a_window_of_another_desktop_brings_that_desktop_into_the_frame() {
        let mut picker = picker(1);
        assert!(picker.shows_home());
        click(&mut picker, Control::Tile(50));
        assert_eq!((picker.desk(0), picker.shows_home()), (1, false));
        let mut screens = picker.screens().to_vec();
        screens[0].desks.pop();
        picker.set_screens(screens, area());
        assert_eq!(picker.desk(0), 0, "a desktop that is gone falls back to the active one");
    }

    #[test]
    fn hiding_a_window_never_picks_it_for_window_sharing() {
        let mut picker = picker(2);
        click(&mut picker, Control::Tile(1));
        click(&mut picker, Control::Source(Source::Window));
        assert!(!picker.marked(1));
        assert_eq!(click(&mut picker, Control::Start), Outcome::Nothing, "no window is picked yet");
        click(&mut picker, Control::Tile(100));
        click(&mut picker, Control::Tile(2));
        let Outcome::Start(request) = click(&mut picker, Control::Start) else { panic!("it starts") };
        assert_eq!((request.source, request.windows), (Source::Window, vec![100, 2]));
        assert_eq!(request.screen, "DP-1", "the monitor of the first window drives the stream");
    }

    #[test]
    fn a_window_hidden_on_one_screen_stays_hidden_when_the_other_is_shared() {
        let mut picker = picker(1);
        click(&mut picker, Control::Tile(1));
        click(&mut picker, Control::Monitor(1));
        assert_eq!(picker.counts(), (0, 1));
        let Outcome::Start(request) = click(&mut picker, Control::Start) else { panic!("it starts") };
        assert_eq!((request.screen.as_str(), request.windows), ("DP-1", vec![1]));
    }

    #[test]
    fn a_fresh_window_list_keeps_the_screen_and_the_hidden_windows() {
        let mut picker = picker(2);
        click(&mut picker, Control::Tile(2));
        let mut screens = picker.screens().to_vec();
        screens[0].desks[0].insert(0, entry(60));
        screens.reverse();
        picker.set_screens(screens, area());
        assert_eq!((picker.screen(), picker.counts()), (1, (1, 4)));
        assert!(picker.marked(2) && !picker.marked(60));
    }

    #[test]
    fn a_shelf_that_got_shorter_scrolls_back_into_view() {
        let mut picker = picker(20);
        assert!(picker.scroll_by(area(), 100));
        let mut screens = picker.screens().to_vec();
        screens.iter_mut().flat_map(|screen| &mut screen.desks).for_each(|desk| desk.truncate(1));
        picker.set_screens(screens, area());
        assert_eq!(picker.scroll(), 0);
    }

    #[test]
    fn a_long_shelf_scrolls_and_the_keyboard_brings_its_tile_into_view() {
        let mut picker = picker(20);
        assert!(!picker.scroll_by(area(), -1));
        assert!(picker.scroll_by(area(), 100));
        let end = picker.scroll();
        assert!(!picker.scroll_by(area(), 1), "it stops at the end");
        picker.scroll_by(area(), -100);
        for _ in 0..21 {
            picker.step(area(), 1);
        }
        assert_eq!((picker.focus, picker.scroll()), (Some(Control::Tile(50)), end));
        picker.step(area(), -20);
        assert_eq!((picker.focus, picker.scroll()), (Some(Control::Tile(1)), 0));
        picker.activate_focused();
        assert!(picker.marked(1));
    }

    #[test]
    fn nothing_overlaps_on_small_and_large_screens() {
        for size in [(1024, 600), (1280, 800), (1366, 768), (1440, 900), (1920, 1080), (3440, 1440), (1080, 1920)] {
            let stage = Stage::new(size.into());
            let bounds = rect(0, 0, size.0, size.1);
            let bands = [stage.header, stage.frame, stage.shelf, stage.bar];
            assert!(bands.iter().all(|band| bounds.contains_rect(*band)), "{size:?}: {stage:?}");
            for pair in bands.windows(2) {
                assert!(pair[0].loc.y + pair[0].size.h <= pair[1].loc.y, "{size:?}: {pair:?}");
            }
        }
        let designed = Stage::new((1440, 900).into());
        assert_eq!((designed.header, designed.frame), (rect(339, 52, 762, 42), rect(339, 112, 762, 476)));
        assert_eq!((designed.shelf, designed.bar), (rect(0, 626, 1440, 152), rect(409, 804, 622, 64)));
        assert!((designed.page_step() - 810.0).abs() < f64::EPSILON);
    }

    #[test]
    fn the_frame_takes_the_shape_of_the_windows_that_will_be_sent() {
        let mut picker = picker(2);
        let stage = Stage::new(area().size);
        picker.activate(Control::Source(Source::Window));
        assert_eq!(picker.stream(&stage), (stage.frame.to_f64(), Vec::new()));
        picker.activate(Control::Tile(1));
        let (frame, slots) = picker.stream(&stage);
        assert!((frame.size.w / frame.size.h - 700.0 / 480.0).abs() < 1e-2);
        assert!((slots[0].1.size.w - frame.size.w).abs() < 1e-6, "one window fills it");
        picker.activate(Control::Tile(100));
        let (frame, slots) = picker.stream(&stage);
        assert_eq!(slots.iter().map(|slot| slot.0).collect::<Vec<_>>(), [1, 100]);
        assert!(slots.iter().all(|(_, slot)| Area::from_size(frame.size).contains_rect(*slot)));
        assert!(!slots[0].1.overlaps(slots[1].1));
    }

    #[test]
    fn enter_starts_unless_cancel_has_the_focus() {
        let mut picker = picker(1);
        picker.focus = Some(Control::Cancel);
        assert_eq!(picker.confirm(), Outcome::Cancel);
        picker.focus = None;
        assert!(matches!(picker.confirm(), Outcome::Start(_)));
    }
}
