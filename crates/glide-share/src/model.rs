use std::collections::HashSet;

use glide_shell::raster::{Rect, rect};
use smithay::utils::{Logical, Point};

pub const WIDTH: i32 = 560;
pub const PAD: i32 = 24;
pub const TITLE_H: i32 = 28;
pub const APP_H: i32 = 20;
pub const TAB_H: i32 = 36;
pub const CHIP_H: i32 = 32;
pub const HINT_H: i32 = 20;
pub const ROW_H: i32 = 48;
pub const BUTTON_H: i32 = 36;
pub const CANCEL_W: i32 = 112;
pub const START_W: i32 = 180;
pub const CURSOR_W: i32 = 192;
const GAP: i32 = 16;
const CHIP_GAP: i32 = 8;
const MOST_ROWS: i32 = 6;
const SCREEN_MARGIN: i32 = 48;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    pub id: u64,
    pub title: String,
    pub app: Option<String>,
    pub desktop: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Screen {
    pub name: String,
    pub windows: Vec<Entry>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Source {
    Screen,
    Window,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Control {
    Source(Source),
    Screen(usize),
    Row(usize),
    Cursor,
    Cancel,
    Start,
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
pub struct Layout {
    pub panel: Rect,
    pub hint: Rect,
    pub list: Rect,
    pub items: Vec<(Control, Rect)>,
}

#[derive(Debug, Clone)]
pub struct Picker {
    pub app: Option<String>,
    pub source: Source,
    pub cursor: bool,
    pub focus: Option<Control>,
    pub hovered: Option<Control>,
    screens: Vec<Screen>,
    screen: usize,
    hidden: HashSet<u64>,
    chosen: Vec<u64>,
    scroll: usize,
}

impl Picker {
    #[must_use]
    pub fn new(app: Option<String>, screens: Vec<Screen>, screen: usize, cursor: bool) -> Self {
        Self {
            app,
            source: Source::Screen,
            cursor,
            focus: None,
            hovered: None,
            screen: screen.min(screens.len().saturating_sub(1)),
            screens,
            hidden: HashSet::new(),
            chosen: Vec::new(),
            scroll: 0,
        }
    }

    pub fn set_screens(&mut self, screens: Vec<Screen>) {
        let name = self.screens.get(self.screen).map(|screen| screen.name.clone());
        self.screen = screens.iter().position(|screen| Some(&screen.name) == name.as_ref()).unwrap_or(0);
        self.screens = screens;
        self.chosen.retain(|id| self.screens.iter().any(|screen| screen.windows.iter().any(|entry| entry.id == *id)));
        self.focus = None;
        self.hovered = None;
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
    pub fn windows(&self) -> &[Entry] {
        self.screens.get(self.screen).map_or(&[], |screen| &screen.windows)
    }

    #[must_use]
    pub const fn scroll(&self) -> usize {
        self.scroll
    }

    #[must_use]
    pub fn marked(&self, id: u64) -> bool {
        match self.source {
            Source::Screen => self.hidden.contains(&id),
            Source::Window => self.chosen.contains(&id),
        }
    }

    #[must_use]
    pub fn can_start(&self) -> bool {
        !self.screens.is_empty() && (self.source == Source::Screen || !self.chosen.is_empty())
    }

    fn rows_in(&self, area: Rect) -> i32 {
        let fixed = self.height_with(0);
        let room = (area.size.h - SCREEN_MARGIN - fixed) / ROW_H;
        i32::try_from(self.windows().len()).unwrap_or(MOST_ROWS).min(MOST_ROWS).min(room).max(1)
    }

    fn height_with(&self, rows: i32) -> i32 {
        let chips = if self.screens.len() > 1 { CHIP_H + GAP } else { 0 };
        PAD + TITLE_H + APP_H + GAP + TAB_H + GAP + chips + HINT_H + CHIP_GAP + rows * ROW_H + GAP + BUTTON_H + PAD
    }

    #[must_use]
    pub fn layout(&self, area: Rect) -> Layout {
        let rows = self.rows_in(area);
        let height = self.height_with(rows);
        let panel = rect(
            area.loc.x + (area.size.w - WIDTH) / 2,
            area.loc.y + ((area.size.h - height) / 2).max(0),
            WIDTH,
            height,
        );
        let inner = WIDTH - PAD * 2;
        let mut items = Vec::new();
        let mut y = PAD + TITLE_H + APP_H + GAP;
        for (index, source) in [Source::Screen, Source::Window].into_iter().enumerate() {
            let x = PAD + i32::try_from(index).unwrap_or(0) * (inner / 2);
            items.push((Control::Source(source), rect(x, y, inner / 2, TAB_H)));
        }
        y += TAB_H + GAP;
        if let Ok(count) = i32::try_from(self.screens.len())
            && count > 1
        {
            let width = (inner - CHIP_GAP * (count - 1)) / count;
            for index in 0..count {
                let chip = rect(PAD + index * (width + CHIP_GAP), y, width, CHIP_H);
                items.push((Control::Screen(usize::try_from(index).unwrap_or(0)), chip));
            }
            y += CHIP_H + GAP;
        }
        let hint = rect(PAD, y, inner, HINT_H);
        y += HINT_H + CHIP_GAP;
        let rows_area = rect(PAD, y, inner, rows * ROW_H);
        let last = self.windows().len().min(self.scroll + usize::try_from(rows).unwrap_or(0));
        for (offset, index) in (self.scroll..last).enumerate() {
            let top = y + i32::try_from(offset).unwrap_or(0) * ROW_H;
            items.push((Control::Row(index), rect(PAD, top, inner, ROW_H)));
        }
        y += rows * ROW_H + GAP;
        let start = rect(WIDTH - PAD - START_W, y, START_W, BUTTON_H);
        items.push((Control::Cursor, rect(PAD, y, CURSOR_W, BUTTON_H)));
        items.push((Control::Cancel, rect(start.loc.x - CHIP_GAP - CANCEL_W, y, CANCEL_W, BUTTON_H)));
        items.push((Control::Start, start));
        Layout { panel, hint, list: rows_area, items }
    }

    #[must_use]
    pub fn control_at(&self, area: Rect, pos: Point<f64, Logical>) -> Option<Control> {
        let layout = self.layout(area);
        let local = pos - layout.panel.loc.to_f64();
        layout.items.into_iter().find(|(_, rect)| rect.to_f64().contains(local)).map(|(control, _)| control)
    }

    pub fn hover(&mut self, area: Rect, pos: Point<f64, Logical>) -> bool {
        let hovered = self.control_at(area, pos);
        std::mem::replace(&mut self.hovered, hovered) != hovered
    }

    pub fn press(&mut self, area: Rect, pos: Point<f64, Logical>) -> Outcome {
        self.focus = None;
        match self.control_at(area, pos) {
            Some(control) => self.activate(control),
            None if self.layout(area).panel.to_f64().contains(pos) => Outcome::Nothing,
            None => Outcome::Cancel,
        }
    }

    pub fn activate(&mut self, control: Control) -> Outcome {
        match control {
            Control::Source(source) => {
                self.source = source;
                self.scroll = 0;
            }
            Control::Screen(index) => {
                if index < self.screens.len() && index != self.screen {
                    self.screen = index;
                    self.scroll = 0;
                    self.chosen.clear();
                }
            }
            Control::Row(index) => {
                let Some(id) = self.windows().get(index).map(|entry| entry.id) else {
                    return Outcome::Nothing;
                };
                match self.source {
                    Source::Screen => {
                        if !self.hidden.remove(&id) {
                            self.hidden.insert(id);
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
            Control::Cursor => self.cursor = !self.cursor,
            Control::Cancel => return Outcome::Cancel,
            Control::Start => return self.start(),
        }
        Outcome::Redraw
    }

    #[must_use]
    pub fn start(&self) -> Outcome {
        let Some(screen) = self.screens.get(self.screen).filter(|_| self.can_start()) else {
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
        let mut order = vec![Control::Source(Source::Screen), Control::Source(Source::Window)];
        if self.screens.len() > 1 {
            order.extend((0..self.screens.len()).map(Control::Screen));
        }
        order.extend((0..self.windows().len()).map(Control::Row));
        order.extend([Control::Cursor, Control::Cancel, Control::Start]);
        let len = i32::try_from(order.len()).unwrap_or(1);
        let at = self.focus.and_then(|focus| order.iter().position(|control| *control == focus));
        let next = match at {
            Some(at) => (i32::try_from(at).unwrap_or(0) + delta).rem_euclid(len),
            None if delta < 0 => len - 1,
            None => 0,
        };
        self.focus = usize::try_from(next).ok().and_then(|next| order.get(next).copied());
        if let Some(Control::Row(index)) = self.focus {
            let rows = usize::try_from(self.rows_in(area)).unwrap_or(1);
            self.scroll = self.scroll.clamp((index + 1).saturating_sub(rows), index);
        }
        Outcome::Redraw
    }

    pub fn scroll_by(&mut self, area: Rect, steps: i32) -> bool {
        let rows = usize::try_from(self.rows_in(area)).unwrap_or(1);
        let most = self.windows().len().saturating_sub(rows);
        let wanted = self.scroll.saturating_add_signed(isize::try_from(steps).unwrap_or(0)).min(most);
        std::mem::replace(&mut self.scroll, wanted) != wanted
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(id: u64) -> Entry {
        Entry { id, title: format!("Window {id}"), app: None, desktop: "Desktop 1".into() }
    }

    fn picker(windows: u64) -> Picker {
        let first = Screen { name: "eDP-1".into(), windows: (1..=windows).map(entry).collect() };
        let second = Screen { name: "DP-1".into(), windows: vec![entry(100)] };
        Picker::new(None, vec![first, second], 0, true)
    }

    fn area() -> Rect {
        rect(1920, 0, 1920, 1080)
    }

    fn centre(picker: &Picker, control: Control) -> Point<f64, Logical> {
        let layout = picker.layout(area());
        let at = layout.items.iter().find(|(item, _)| *item == control).expect("control is laid out").1;
        (layout.panel.loc + at.loc + Point::from((at.size.w / 2, at.size.h / 2))).to_f64()
    }

    fn click(picker: &mut Picker, control: Control) -> Outcome {
        let pos = centre(picker, control);
        picker.press(area(), pos)
    }

    #[test]
    fn a_whole_screen_leaves_out_the_windows_that_were_marked() {
        let mut picker = picker(3);
        assert_eq!(click(&mut picker, Control::Row(1)), Outcome::Redraw);
        assert_eq!(click(&mut picker, Control::Row(2)), Outcome::Redraw);
        assert_eq!(click(&mut picker, Control::Row(2)), Outcome::Redraw, "a second click shows it again");
        let wanted = Request { source: Source::Screen, screen: "eDP-1".into(), windows: vec![2], cursor: true };
        assert_eq!(click(&mut picker, Control::Start), Outcome::Start(wanted));
    }

    #[test]
    fn hiding_a_window_never_picks_it_for_window_sharing() {
        let mut picker = picker(2);
        click(&mut picker, Control::Row(0));
        click(&mut picker, Control::Source(Source::Window));
        assert!(!picker.marked(1));
        assert_eq!(click(&mut picker, Control::Start), Outcome::Nothing, "no window is picked yet");
        click(&mut picker, Control::Row(1));
        let Outcome::Start(request) = click(&mut picker, Control::Start) else { panic!("it starts") };
        assert_eq!((request.source, request.windows), (Source::Window, vec![2]));
    }

    #[test]
    fn a_window_hidden_on_one_screen_stays_hidden_when_the_other_is_shared() {
        let mut picker = picker(1);
        click(&mut picker, Control::Row(0));
        click(&mut picker, Control::Screen(1));
        let Outcome::Start(request) = click(&mut picker, Control::Start) else { panic!("it starts") };
        assert_eq!((request.screen.as_str(), request.windows), ("DP-1", vec![1]));
    }

    #[test]
    fn a_fresh_window_list_keeps_the_screen_and_the_hidden_windows() {
        let mut picker = picker(2);
        click(&mut picker, Control::Row(1));
        let mut screens = picker.screens().to_vec();
        screens[0].windows.insert(0, entry(50));
        screens.reverse();
        picker.set_screens(screens);
        assert_eq!(picker.windows().len(), 3);
        assert!(picker.marked(2) && !picker.marked(50));
    }

    #[test]
    fn a_long_list_scrolls_and_the_keyboard_brings_its_row_into_view() {
        let mut picker = picker(20);
        assert!(!picker.scroll_by(area(), -1));
        assert!(picker.scroll_by(area(), 100));
        assert_eq!(picker.scroll(), 14);
        picker.scroll_by(area(), -100);
        for _ in 0..4 + 10 {
            picker.step(area(), 1);
        }
        assert_eq!(picker.focus, Some(Control::Row(9)));
        assert_eq!(picker.scroll(), 4);
        picker.activate_focused();
        assert!(picker.marked(10));
    }

    #[test]
    fn everything_fits_a_small_screen_and_nothing_overlaps() {
        let picker = picker(20);
        let small = rect(0, 0, 1024, 600);
        let layout = picker.layout(small);
        assert!(layout.panel.size.h <= small.size.h, "{:?}", layout.panel);
        let panel = Rect::from_size(layout.panel.size);
        for (index, (control, at)) in layout.items.iter().enumerate() {
            assert!(panel.contains_rect(*at), "{control:?} leaves the panel");
            for (other, below) in &layout.items[index + 1..] {
                assert!(!at.overlaps(*below), "{control:?} covers {other:?}");
            }
        }
    }

    #[test]
    fn a_click_outside_or_enter_on_cancel_cancels() {
        let mut picker = picker(1);
        assert_eq!(picker.press(area(), Point::from((1925.0, 5.0))), Outcome::Cancel);
        picker.focus = Some(Control::Cancel);
        assert_eq!(picker.confirm(), Outcome::Cancel);
        picker.focus = None;
        assert!(matches!(picker.confirm(), Outcome::Start(_)));
    }
}
