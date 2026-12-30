use glide_paint::{Painter, TextAlign};
use glide_shell::field::TextField;
use glide_shell::popup_menu::{PADDING, ROW_HEIGHT, ROW_RADIUS, Shape, WIDTH, text_px};
use glide_shell::raster::{Canvas, ShellRenderer, rect};
use glide_theme::motion::{t1, t2};
use glide_theme::{Color, DockTheme, TextStyle};
use smithay::backend::renderer::element::memory::MemoryRenderBuffer;
use smithay::utils::{Logical, Point, Rectangle};

use crate::{
    ARRIVAL_DROP, Buffers, Dock, DockAction, DockItem, DockMenu, DockMenuItem, Frame, MenuEntry, PRESS_RADIUS,
    RUN_DOTS_MAX, RunState, RunningApp, Signal, arrival, cached, draw_panel, layer_alpha, press_layer_color,
    push_run_indicator, scale_or_one, unit_alpha,
};

const NAME: TextStyle = TextStyle { weight: 600, ..TextStyle::LAUNCHER_CAPTION };
const NAME_LINE: i32 = 18;
const COUNT_LINE: i32 = 16;
const LABEL_MAX: i32 = 96;
const LABEL_GAP: i32 = 10;
const LABEL_END: i32 = 14;
const GRID_ICON: i32 = 20;
const GRID_TILE: i32 = 44;
const GRID_GAP: i32 = 2;
const GRID_LIMIT: usize = 4;
const NAME_LIMIT: usize = 24;
const RENAME_SHAPE: Shape = Shape { rows: 1, header: false, split: None };

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunningGroup {
    pub id: u64,
    pub name: String,
    pub apps: Vec<(String, String)>,
    pub windows: usize,
    pub focused: bool,
    pub hidden: bool,
}

#[derive(Debug, Clone, Default)]
pub struct Running {
    pub apps: Vec<RunningApp>,
    pub groups: Vec<RunningGroup>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct GroupTile {
    group: RunningGroup,
    count: String,
    label: i32,
}

impl GroupTile {
    fn new(group: RunningGroup) -> Self {
        let painter = glide_paint::current();
        let count = glide_shell::i18n::window_count(group.windows);
        let label = text_px(&painter, &group.name, &NAME).max(text_px(&painter, &count, &TextStyle::CAP));
        Self { group, count, label: label.min(LABEL_MAX) }
    }

    fn looks_like(&self, other: &Self) -> bool {
        let group = RunningGroup { focused: other.group.focused, ..self.group.clone() };
        group == other.group && self.count == other.count && self.label == other.label
    }
}

fn item_key(id: u64) -> String {
    format!("group-{id}")
}

impl DockItem {
    pub(crate) fn group(id: u64, name: &str, first: bool) -> Self {
        Self { separator_before: first, action: DockAction::Group(id), ..Self::app(&item_key(id), name, "") }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum GroupLayer {
    Hover,
    Press,
    Front,
}

impl GroupLayer {
    fn colour(self, theme: &DockTheme) -> Color {
        match self {
            Self::Hover => theme.hover_layer,
            Self::Press => press_layer_color(theme),
            Self::Front => theme.fallback_background,
        }
    }
}

impl Dock {
    pub fn set_groups(&mut self, groups: Vec<RunningGroup>) -> bool {
        let tiles: Vec<GroupTile> = groups.into_iter().map(GroupTile::new).collect();
        if tiles == self.groups {
            return false;
        }
        for (item, raster) in self.items.iter().zip(&mut self.tiles) {
            let new = tiles.iter().find(|tile| item.action == DockAction::Group(tile.group.id));
            let old = self.groups.iter().find(|tile| item.action == DockAction::Group(tile.group.id));
            if new.zip(old).is_some_and(|(new, old)| !new.looks_like(old)) {
                raster.clear();
            }
        }
        self.groups = tiles;
        true
    }

    pub(crate) fn group_items(&self) -> impl Iterator<Item = DockItem> {
        self.groups.iter().enumerate().map(|(slot, tile)| DockItem::group(tile.group.id, &tile.group.name, slot == 0))
    }

    pub(crate) fn group_tile(&self, id: u64) -> Option<&GroupTile> {
        self.groups.iter().find(|tile| tile.group.id == id)
    }

    pub(crate) fn group_run_state(&self, id: u64) -> RunState {
        self.group_tile(id).map_or_else(RunState::default, |tile| RunState {
            running: !tile.group.hidden,
            focused: tile.group.focused,
            windows: u8::try_from(tile.group.windows.min(usize::from(RUN_DOTS_MAX))).unwrap_or(RUN_DOTS_MAX),
            signal: Signal::Quiet,
        })
    }

    fn label_in(&self, item: &DockItem, theme: &DockTheme) -> i32 {
        let DockAction::Group(id) = item.action else {
            return 0;
        };
        self.group_tile(id).map_or(0, |tile| LABEL_GAP + tile.label + LABEL_END - tile_inset(theme))
    }

    pub(crate) fn label_width(&self, item: &DockItem) -> i32 {
        if self.tiles_only { 0 } else { self.label_in(item, &self.theme) }
    }

    pub(crate) fn fit_labels(&mut self, tiles: i32, available: i32) {
        let labels: i32 = self.items.iter().map(|item| self.label_in(item, &self.base_theme)).sum();
        let lines_fit = self.base_theme.item_size >= NAME_LINE + COUNT_LINE;
        self.show_labels(lines_fit && tiles + labels <= available);
    }

    fn show_labels(&mut self, show: bool) {
        if self.tiles_only == show {
            self.tiles_only = !show;
            for (item, raster) in self.items.iter().zip(&mut self.tiles) {
                if matches!(item.action, DockAction::Group(_)) {
                    raster.clear();
                }
            }
        }
    }

    #[must_use]
    pub fn group_tile_rect(&self, area: Rectangle<i32, Logical>, id: u64) -> Option<Rectangle<i32, Logical>> {
        let mut rect = self.tile_rect_for_app(area, &item_key(id))?;
        rect.size.w = rect.size.h;
        Some(rect)
    }

    pub(crate) fn group_menu(&self, id: u64) -> Vec<MenuEntry> {
        let hidden = self.group_tile(id).is_some_and(|tile| tile.group.hidden);
        let toggle = if hidden { DockMenuItem::ShowGroup } else { DockMenuItem::HideGroup };
        [toggle, DockMenuItem::RenameGroup, DockMenuItem::DissolveGroup, DockMenuItem::CloseGroup]
            .map(MenuEntry::fixed)
            .to_vec()
    }

    pub(crate) fn group_title(&self, index: usize) -> Option<(String, String)> {
        let Some(DockAction::Group(id)) = self.action(index) else {
            return None;
        };
        self.group_tile(id).map(|tile| (tile.group.name.clone(), tile.count.clone()))
    }

    pub fn begin_rename(&mut self, id: u64, area: Rectangle<i32, Logical>) -> bool {
        self.fit_to(area);
        let Some(index) = self.items.iter().position(|item| item.action == DockAction::Group(id)) else {
            return false;
        };
        let tile = self.item_rects(area)[index];
        let mut field = TextField::default();
        field.insert_str(&self.items[index].name);
        field.select_all();
        self.menu = Some(DockMenu {
            index,
            entries: Vec::new(),
            rect: glide_shell::popup_menu::place_above(tile, area, RENAME_SHAPE),
            hovered: None,
            title: String::new(),
            field: Some(field),
        });
        self.menu_rows.clear();
        self.menu_reveal.open(t2());
        self.tooltip_reveal.close(t1());
        true
    }

    #[must_use]
    pub fn is_renaming(&self) -> bool {
        self.open_menu_state().is_some_and(|menu| menu.field.is_some())
    }

    pub fn edit_name<R>(&mut self, edit: impl FnOnce(&mut TextField) -> R) -> bool {
        let field = self.menu.as_mut().filter(|_| self.menu_reveal.is_open()).and_then(|menu| menu.field.as_mut());
        let Some(field) = field else {
            return false;
        };
        let mut edited = field.clone();
        edit(&mut edited);
        if edited.text().chars().count() > NAME_LIMIT || edited == *field {
            return false;
        }
        *field = edited;
        true
    }

    pub fn finish_rename(&mut self) -> Option<(u64, String)> {
        let menu = self.open_menu_state()?;
        let name = menu.field.as_ref()?.text().trim().to_string();
        let action = self.action(menu.index);
        self.close_menu();
        match action {
            Some(DockAction::Group(id)) if !name.is_empty() => Some((id, name)),
            _ => None,
        }
    }
}

const fn tile_inset(theme: &DockTheme) -> i32 {
    (theme.item_size - theme.icon_size) / 2
}

fn grid_slots(theme: &DockTheme, count: usize) -> (i32, Vec<(i32, i32)>) {
    let side = (theme.icon_size * GRID_ICON / GRID_TILE).max(1);
    let count = count.min(GRID_LIMIT);
    let span = |cells: usize| {
        let cells = i32::try_from(cells).unwrap_or(1);
        cells * side + (cells - 1) * GRID_GAP
    };
    let inset = tile_inset(theme);
    let left = inset + (theme.icon_size - span(count.min(2))) / 2;
    let top = inset + (theme.icon_size - span(count.div_ceil(2))) / 2;
    let slots = (0..count)
        .map(|slot| {
            let (column, row) = (i32::from(slot % 2 == 1), i32::from(slot >= 2));
            (left + column * (side + GRID_GAP), top + row * (side + GRID_GAP))
        })
        .collect();
    (side, slots)
}

fn paint_group(
    painter: &Painter, theme: &DockTheme, tile: &GroupTile, icons: &mut glide_shell::icon::IconLoader,
    (width, scale): (i32, i32),
) -> Option<Canvas<'static>> {
    let mut c = Canvas::new(width, theme.item_size, scale_or_one(scale))?;
    let inset = tile_inset(theme);
    let well = rect(inset, inset, theme.icon_size, theme.icon_size);
    c.fill(well, theme.fallback_background, glide_theme::shape::R3);
    let (side, slots) = grid_slots(theme, tile.group.apps.len());
    for ((app_id, name), (x, y)) in tile.group.apps.iter().zip(slots) {
        if let Some(icon) = icons.load(app_id, side * c.scale) {
            c.blit_square(icon, side, (x, y));
        } else {
            let cell = rect(x, y, side, side);
            c.fill(cell, theme.fallback_background, glide_theme::shape::R1);
            let initial = glide_shell::icon::fallback_initial(name);
            c.text_in(painter, cell, TextAlign::Center, &initial, theme.fallback_text, &TextStyle::CAP);
        }
    }
    if width > theme.item_size {
        let left = inset + theme.icon_size + LABEL_GAP;
        let top = (theme.item_size - NAME_LINE - COUNT_LINE) / 2;
        let ink = if tile.group.hidden { theme.fallback_text } else { theme.menu_text };
        let name = (left, left + tile.label, top, top + NAME_LINE);
        c.text(painter, name, TextAlign::Left, &tile.group.name, ink, &NAME);
        let count = (left, left + tile.label, top + NAME_LINE, top + NAME_LINE + COUNT_LINE);
        c.text(painter, count, TextAlign::Left, &tile.count, theme.fallback_text, &TextStyle::CAP);
    }
    Some(c)
}

pub(crate) fn push_group<R: ShellRenderer>(
    dock: &mut Dock, frame: &mut Frame<'_, R>, (index, id): (usize, u64), rect: Rectangle<i32, Logical>, opacity: f32,
) {
    let (painter, theme, scale) = (frame.painter, frame.theme, frame.output_scale);
    let key = dock.items[index].app_id.clone();
    let arrive = arrival(&dock.arrivals, &key, glide_ui::clock::now());
    let opacity = opacity * glide_theme::motion::assist(arrive) as f32;
    let at = rect.loc.to_f64() + Point::from((0.0, ARRIVAL_DROP * (1.0 - arrive)));
    let width = rect.size.w;
    let tile = dock.groups.iter().find(|tile| tile.group.id == id);
    let icons = &mut dock.icons;
    let buffer = cached(&mut dock.tiles[index], scale, || {
        Some(paint_group(painter, theme, tile?, icons, (width, scale))?.finish())
    });
    frame.push(buffer, at, opacity, None);

    let press = layer_alpha(&dock.press_layers, &key, t1()).clamp(0.0, 1.0);
    let layers = [
        (GroupLayer::Hover, layer_alpha(&dock.hover_layers, &key, t1()) * (1.0 - press)),
        (GroupLayer::Press, press),
        (GroupLayer::Front, layer_alpha(&dock.focus_wells, &key, t2())),
    ];
    if dock.rasters.group_layers.len() > 32 {
        dock.rasters.group_layers.clear();
    }
    for (layer, level) in layers.into_iter().filter(|(_, level)| *level > 0.0) {
        let radius = if layer == GroupLayer::Press { PRESS_RADIUS } else { theme.item_radius };
        let buffer = cached(&mut dock.rasters.group_layers, (layer, width, scale), || {
            draw_panel((width, theme.item_size), layer.colour(theme), radius, scale)
        });
        frame.push(buffer, at, opacity * unit_alpha(level), None);
    }
    push_run_indicator(dock, frame, index, rect, dock.run_alpha(&key), opacity);
}

pub(crate) type FieldRasters = Buffers<(String, usize, bool, i32)>;

pub(crate) fn rename_buffer<'a>(
    cache: &'a mut FieldRasters, painter: &Painter, theme: &DockTheme, field: &TextField, scale: i32,
) -> Option<&'a MemoryRenderBuffer> {
    let key = (field.text().to_string(), field.caret(), field.selection().is_some(), scale);
    if !cache.contains_key(&key) {
        cache.retain(|(text, caret, selected, _), _| (text, *caret, *selected) == (&key.0, key.1, key.2));
    }
    cached(cache, key, || Some(paint_rename(painter, theme, field, scale)?.finish()))
}

fn paint_rename(painter: &Painter, theme: &DockTheme, field: &TextField, scale: i32) -> Option<Canvas<'static>> {
    let size = (WIDTH, glide_shell::popup_menu::height(RENAME_SHAPE));
    let radius = glide_shell::popup_menu::RADIUS;
    let mut c = Canvas::popover(size, scale_or_one(scale), radius, theme.menu_background, theme.menu_border)?;
    let well = rect(PADDING, PADDING, WIDTH - PADDING * 2, ROW_HEIGHT);
    c.fill(well, theme.fallback_background, ROW_RADIUS);
    c.stroke(well, 1.0, ROW_RADIUS, theme.focused_color);
    let style = &TextStyle::MENU_ITEM;
    let (left, right) = (well.loc.x + glide_shell::popup_menu::ROW_PAD_X, WIDTH - PADDING * 2);
    let text = field.text();
    let caret = text_px(painter, &text[..field.caret()], style).min(right - left);
    let line = |x: i32, w: i32| rect(x, well.loc.y + 8, w, ROW_HEIGHT - 16);
    if field.selection().is_some() {
        let width = text_px(painter, text, style).min(right - left);
        c.fill(line(left, width), theme.focused_color.with_alpha(0.35), 0.0);
    }
    let band = (left, right, well.loc.y, well.loc.y + ROW_HEIGHT);
    c.text(painter, band, TextAlign::Left, text, theme.menu_text, style);
    c.fill(line(left + caret, 1), theme.menu_text, 0.0);
    Some(c)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{DockConfig, PressOutcome, config::DockAutohide};
    use smithay::utils::Size;

    fn area(width: i32) -> Rectangle<i32, Logical> {
        Rectangle::new(Point::from((0, 0)), Size::from((width, 1080)))
    }

    fn app(id: &str) -> RunningApp {
        RunningApp { app_id: id.into(), name: id.into(), focused: false, windows: 1 }
    }

    fn group(id: u64, name: &str, windows: usize) -> RunningGroup {
        let apps = (0..windows.min(4)).map(|n| (format!("app{n}"), format!("App {n}"))).collect();
        RunningGroup { id, name: name.into(), apps, windows, focused: false, hidden: false }
    }

    fn dock(apps: usize, groups: Vec<RunningGroup>) -> Dock {
        let config =
            DockConfig { theme: DockTheme::default(), autohide: DockAutohide::Smart, items: vec![], pins: vec![] };
        let mut dock = Dock::new(&config);
        dock.set_groups(groups);
        dock.set_running(&(0..apps).map(|n| app(&format!("app{n}"))).collect::<Vec<_>>());
        dock.fit_to(area(1920));
        dock
    }

    fn centre(rect: Rectangle<i32, Logical>) -> Point<f64, Logical> {
        let rect = rect.to_f64();
        rect.loc + Point::from((rect.size.w / 2.0, rect.size.h / 2.0))
    }

    #[test]
    fn groups_stand_between_the_apps_and_the_launcher_with_a_line_on_each_side() {
        let dock = dock(3, vec![group(7, "Work", 3), group(9, "Home", 1)]);
        let actions: Vec<DockAction> = dock.items().iter().map(|item| item.action).collect();
        let app = DockAction::Activate;
        let expected = [app, app, app, DockAction::Group(7), DockAction::Group(9), DockAction::OpenLauncher];
        assert_eq!(actions, expected);
        let lines: Vec<bool> = dock.items().iter().map(|item| item.separator_before).collect();
        assert_eq!(lines, [false, false, false, true, false, true]);

        let rects = dock.item_rects(area(1920));
        let shell = dock.rect(area(1920));
        for pair in rects.windows(2) {
            assert!(pair[0].loc.x + pair[0].size.w < pair[1].loc.x);
        }
        assert!(rects.iter().all(|rect| shell.contains_rect(*rect)));
        let button = rects[3];
        assert_eq!(button.size.h, 56);
        let label = dock.groups[0].label;
        assert_eq!(button.size.w, 6 + 44 + 10 + label + 14, "tile, gap, label and the end margin");
        let last_letter = Point::from((f64::from(button.loc.x + button.size.w - 15), centre(button).y));
        assert_eq!(dock.item_at(area(1920), last_letter), Some(3), "the label is part of the button");
        assert_eq!(dock.group_tile_rect(area(1920), 7).map(|rect| rect.size), Some(Size::from((56, 56))));
    }

    #[test]
    fn a_long_name_takes_no_more_than_its_limit() {
        let dock = dock(1, vec![group(1, "A very long name for a group", 2)]);
        assert_eq!(dock.groups[0].label, LABEL_MAX);
    }

    #[test]
    fn a_crowded_dock_drops_the_text_before_it_shrinks_the_items() {
        let mut dock = dock(10, vec![group(1, "Work", 3), group(2, "Home", 2)]);
        let full = dock.rect(area(1920)).size.w;
        let room = full + glide_theme::spacing::SP2 * 2;
        dock.fit_to(area(room));
        assert!(!dock.tiles_only);
        dock.fit_to(area(room - 1));
        assert!(dock.tiles_only);
        assert_eq!(dock.theme.item_size, 56, "the tiles keep their size while the text is gone");
        assert_eq!(dock.item_rects(area(room - 1))[10].size.w, 56);
        dock.fit_to(area(500));
        assert!(dock.theme.item_size < 56 && dock.rect(area(500)).size.w <= 500);
        dock.fit_to(area(1920));
        assert_eq!(dock.rect(area(1920)).size.w, full, "the text comes back with the room");
    }

    #[test]
    fn a_small_item_has_no_room_for_two_lines_of_text() {
        let mut dock = dock(1, vec![group(1, "Work", 2)]);
        for (item, icon, tiles_only) in [(44, 34, false), (33, 26, true)] {
            dock.base_theme.item_size = item;
            dock.base_theme.icon_size = icon;
            dock.fit_to(area(1920));
            assert_eq!(dock.tiles_only, tiles_only, "item {item}");
        }
    }

    #[test]
    fn the_mark_tells_front_behind_and_hidden_apart() {
        let front = RunningGroup { focused: true, ..group(1, "Work", 5) };
        let hidden = RunningGroup { hidden: true, ..group(3, "Post", 2) };
        let dock = dock(1, vec![front, group(2, "Home", 2), hidden]);
        assert!(dock.run[1].focused && dock.run[1].shows_indicator());
        assert!(!dock.run[2].focused && dock.run[2].shows_indicator());
        assert_eq!((dock.run[1].dots(), dock.run[2].dots()), (3, 2));
        assert!(!dock.run[3].shows_indicator(), "a hidden group carries no mark");
        assert!(dock.focus_wells.contains_key("group-1") && !dock.focus_wells.contains_key("group-2"));
    }

    #[test]
    fn an_update_redraws_only_the_group_whose_look_changed() {
        let mut dock = dock(1, vec![group(1, "Work", 2), group(2, "Home", 2)]);
        let painted = |dock: &Dock| dock.tiles.iter().map(std::collections::HashMap::len).collect::<Vec<_>>();
        let blank = || glide_shell::raster::buffer_from(&[0; 4], 1, 1, 1);
        for tile in &mut dock.tiles {
            tile.insert(1, blank());
        }
        let same = vec![group(1, "Work", 2), group(2, "Home", 2)];
        assert!(!dock.set_groups(same));
        assert!(dock.set_groups(vec![RunningGroup { focused: true, ..group(1, "Work", 2) }, group(2, "Home", 2)]));
        dock.set_running(&[app("app0")]);
        assert_eq!(painted(&dock), [1, 1, 1, 1], "coming to the front moves the mark, not the picture");
        assert!(dock.set_groups(vec![group(1, "Work", 3), group(2, "Home", 2)]));
        dock.set_running(&[app("app0")]);
        assert_eq!(painted(&dock), [1, 0, 1, 1]);
    }

    #[test]
    fn pressing_a_group_clicks_it_and_never_drags_it() {
        let mut dock = dock(2, vec![group(5, "Work", 2)]);
        let button = centre(dock.item_rects(area(1920))[2]);
        dock.begin_press(2, button, area(1920));
        assert!(!dock.drag_motion(button + Point::from((30.0, 0.0))) && !dock.is_dragging());
        assert_eq!(dock.end_press(area(1920), button), PressOutcome::Click(2));
        dock.begin_press(2, button, area(1920));
        assert_eq!(dock.end_press(area(1920), Point::from((1.0, 1.0))), PressOutcome::Nothing);
        assert!(!dock.toggle_pinned(2, None), "a group is never pinned");
    }

    #[test]
    fn the_menu_names_what_a_click_would_do_and_keeps_closing_apart() {
        use DockMenuItem::{CloseGroup, DissolveGroup, HideGroup, RenameGroup, ShowGroup};
        let hidden = RunningGroup { hidden: true, ..group(2, "Home", 1) };
        let mut dock = dock(1, vec![group(1, "Work", 2), hidden]);
        let items = |dock: &Dock, index| {
            dock.menu_entries(index, &crate::MenuContext::default()).iter().map(|entry| entry.item).collect::<Vec<_>>()
        };
        assert_eq!(items(&dock, 1), [HideGroup, RenameGroup, DissolveGroup, CloseGroup]);
        assert_eq!(items(&dock, 2), [ShowGroup, RenameGroup, DissolveGroup, CloseGroup]);

        assert!(dock.open_menu(1, area(1920), &crate::MenuContext::default()));
        let (menu, shape) = (dock.menu_rect().unwrap(), dock.open_menu_state().unwrap().shape());
        assert_eq!((menu.size.w, shape.split, shape.header), (224, Some(3), false));
        for (row, item) in items(&dock, 1).into_iter().enumerate() {
            let at = centre(glide_shell::popup_menu::row_rect(menu, shape, row));
            assert_eq!(dock.menu_item_at(at), Some(item));
        }
        assert!(dock.menu_step(-1));
        assert_eq!(dock.menu_selected(), Some((1, CloseGroup)), "the keyboard walks the same rows");
    }

    #[test]
    fn renaming_starts_with_the_name_selected_and_ends_with_a_name_that_fits() {
        let mut dock = dock(1, vec![group(4, "Work", 2)]);
        assert!(!dock.is_renaming() && !dock.begin_rename(9, area(1920)));
        dock.open_menu(1, area(1920), &crate::MenuContext::default());
        assert!(dock.begin_rename(4, area(1920)) && dock.is_renaming());
        let type_in = |dock: &mut Dock, text: &str| text.chars().filter(|ch| dock.edit_name(|f| f.insert(*ch))).count();
        assert_eq!(type_in(&mut dock, "Дім"), 3);
        assert_eq!(dock.finish_rename(), Some((4, "Дім".into())), "typing replaces the selected name");
        assert!(!dock.is_renaming() && dock.finish_rename().is_none());

        dock.begin_rename(4, area(1920));
        assert_eq!(type_in(&mut dock, &"x".repeat(30)), NAME_LIMIT);
        assert!(dock.edit_name(TextField::backspace));
        assert_eq!(dock.finish_rename().map(|(_, name)| name.len()), Some(NAME_LIMIT - 1));

        dock.begin_rename(4, area(1920));
        assert!(dock.edit_name(TextField::backspace));
        assert_eq!(dock.finish_rename(), None, "an empty name keeps the old one");
        dock.begin_rename(4, area(1920));
        assert!(dock.close_menu() && !dock.is_renaming(), "closing the panel cancels it");
        assert!(!dock.edit_name(|field| field.insert('x')));
    }

    #[test]
    fn viewers_get_only_the_groups_they_were_given() {
        let own = dock(2, vec![group(1, "Work", 3), group(2, "Home", 1)]);
        let seen = own.for_viewers(None, &Running { apps: vec![app("app0")], groups: vec![group(1, "Work", 1)] });
        let groups =
            |dock: &Dock| dock.groups.iter().map(|tile| (tile.group.id, tile.group.windows)).collect::<Vec<_>>();
        assert_eq!(groups(&seen), [(1, 1)]);
        assert!(!seen.items().iter().any(|item| item.app_id == "group-2" || item.name == "Home"));
        let later = own.for_viewers(Some(seen), &Running::default());
        assert!(!later.items().iter().any(|item| matches!(item.action, DockAction::Group(_))));
        assert_eq!(groups(&own), [(1, 3), (2, 1)], "the person's own dock is untouched");
    }

    #[test]
    fn the_icons_sit_in_a_centred_grid() {
        let theme = DockTheme::default();
        let (side, four) = grid_slots(&theme, 7);
        assert_eq!((side, four.len()), (20, 4));
        assert_eq!(four, [(7, 7), (29, 7), (7, 29), (29, 29)]);
        assert_eq!(grid_slots(&theme, 2).1, [(7, 18), (29, 18)]);
        assert_eq!(grid_slots(&theme, 1).1, [(18, 18)]);
        let small = DockTheme { item_size: 44, icon_size: 34, ..DockTheme::default() };
        assert_eq!(grid_slots(&small, 4), (15, vec![(6, 6), (23, 6), (6, 23), (23, 23)]));
    }

    #[test]
    fn the_preview_of_a_group_is_titled() {
        let mut dock = dock(1, vec![group(1, "Work", 2)]);
        let window = |id| crate::preview::PreviewWindow { id, title: "a".into(), minimized: false, size: (800, 600) };
        dock.show_preview(0, vec![window(1)]);
        let plain = dock.preview_layout(area(1920)).unwrap().panel.size;
        dock.show_preview(1, vec![window(1)]);
        let titled = dock.preview_layout(area(1920)).unwrap();
        assert_eq!(titled.panel.size.h, plain.h + 28);
        assert!(titled.thumbs[0].frame.loc.y >= titled.panel.loc.y + 12 + 28);
    }

    #[test]
    #[ignore = "writes preview PNGs to $GLIDE_DOCK_PREVIEW"]
    fn group_preview() {
        use glide_shell::image::Image;
        let Some(dir) = std::env::var_os("GLIDE_DOCK_PREVIEW") else {
            return;
        };
        let painter = Painter::new(14.0, None);
        let scale = 2;
        for (item, icon) in [(56, 44), (44, 34)] {
            for appearance in [glide_theme::Appearance::Dark, glide_theme::Appearance::Light] {
                let tokens = glide_theme::Tokens::new(appearance, glide_theme::Accent::Blue);
                let theme = DockTheme { item_size: item, icon_size: icon, ..DockTheme::from_tokens(&tokens) };
                let mut icons = glide_shell::icon::IconLoader::new(None);
                let named = |hidden, name: &str, n| GroupTile::new(RunningGroup { hidden, ..group(1, name, n) });
                let mut sheet = Canvas::new(640, 160, scale).expect("sheet");
                sheet.fill(sheet.full(), theme.menu_background, 0.0);
                let mut x = 12;
                for tile in
                    [named(false, "Робота", 3), named(false, "Дуже довга назва групи", 5), named(true, "Дім", 1)]
                {
                    let width = item + LABEL_GAP + tile.label + LABEL_END - tile_inset(&theme);
                    let button = paint_group(&painter, &theme, &tile, &mut icons, (width, scale)).expect("button");
                    sheet.blit(&button.buf, rect(x, 12, width, item));
                    x += width + 4;
                }
                let mut field = TextField::default();
                field.insert_str("Робота");
                let typed = paint_rename(&painter, &theme, &field, scale).expect("field");
                sheet.blit(&typed.buf, rect(12, 90, typed.w, typed.h));
                field.select_all();
                let selected = paint_rename(&painter, &theme, &field, scale).expect("field");
                sheet.blit(&selected.buf, rect(260, 90, selected.w, selected.h));
                let (w, h) = ((sheet.w * scale) as u32, (sheet.h * scale) as u32);
                let png = Image::from_bgra(w, h, sheet.buf).expect("image").png().expect("png");
                let file = format!("dock-groups-{item}-{appearance:?}.png").to_lowercase();
                std::fs::write(std::path::Path::new(&dir).join(file), png).expect("write");
            }
        }
    }
}
