use std::cell::RefCell;

use glide_theme::shape::{R_ROUND, R2, R3};
use glide_theme::spacing::{SP1, SP2, SP3, SP4};
use glide_theme::{Color, TextStyle};

use super::clipboard::{Control, File, Filter, History, Kind, Picture, Record};
use super::passwords_view::{draw_search, icon, keycap, keycap_width, lowercase_first, place};
use super::{
    BUTTON_HEIGHT, HEIGHT, LocalRect, Logical, MemoryRenderBuffer, MemoryRenderBufferRenderElement, OpenPopup, PAD_X,
    POPUP_GAP, Point, Rectangle, Scale, Size, Slot, Topbar, TopbarTheme, local_rect, push_popup_buffer,
    push_popup_shadow,
};
use crate::i18n::{Key, LocalDay, plural, t};
use crate::paint::{Painter, TextAlign};
use crate::popup_menu::text_px as text_w;
use crate::raster::{Canvas, ShellRenderer};
use glide_shell::scroll::ScrollDelta;

pub const APPLET_W: i32 = 28;
pub const COPIED_FOR: std::time::Duration = std::time::Duration::from_millis(1200);
const WIDTH: i32 = super::passwords_view::WIDTH;
const MAX_H: i32 = 640;
const FIELD_H: i32 = 34;
const CHIP_H: i32 = 28;
const CHIP_GAP: i32 = 2;
const NOTICE_H: i32 = 48;
const HEADING_H: i32 = 28;
const ROW_H: i32 = 48;
const IMAGE_ROW_H: i32 = 72;
const TILE: i32 = 32;
const THUMB: (i32, i32) = (100, 56);
const TOOL: i32 = 28;
const NOTHING_H: i32 = 48;
const FOOTER_H: i32 = 34;
const HINT_H: i32 = 36;
const EMPTY_H: i32 = 212;
const EMPTY_PAD: i32 = 24;
const BADGE: i32 = 7;
const SCROLL_W: i32 = 3;
const NOTCH: f64 = 2.0 * ROW_H as f64;

const CARD_W: i32 = 320;
const CARD_BODY_W: i32 = CARD_W - SP3 * 2;
const CARD_BODY_H: i32 = 266;
const CARD_LINES: usize = (CARD_BODY_H / LINE_H) as usize;
const CARD_FILES: usize = 8;
const FILE_H: i32 = 32;
const SWATCH_H: i32 = 96;
const LINE_H: i32 = 19;
const FACT_H: i32 = 16;
const FACT_LABEL_W: i32 = 72;
const READ_CHARS: usize = 20_000;
const READ_LINES: usize = 400;
const LINE_CHARS: usize = 40;

const CLIP_SVG: &str = "<path d=\"M8 4h8v4H8zM16 5.5h2a1.5 1.5 0 0 1 1.5 1.5v12.5a1.5 1.5 0 0 1-1.5 1.5H6a1.5 1.5 0 0 1-1.5-1.5V7A1.5 1.5 0 0 1 6 5.5h2\"/>";
const DONE_SVG: &str = "<path stroke-width=\"2.2\" d=\"M5 12.5l4.5 4.5L19 7.5\"/>";
const PIN_SVG: &str = "<path d=\"M9 3h6l-1 6 3 3v2H7v-2l3-3zM12 14v7\"/>";
const DROP_SVG: &str = "<path d=\"M6 6l12 12M18 6 6 18\"/>";
const PAUSE_SVG: &str = "<path d=\"M8 5v14M16 5v14\"/>";
const PLAY_SVG: &str = "<path d=\"M8 5l11 7-11 7z\"/>";
const TRASH_SVG: &str = "<path d=\"M4 7h16M9 7V4h6v3M6 7l1 14h10l1-14M10 11v6M14 11v6\"/>";
const FILES_SVG: &str = "<path d=\"M8 3h7l4 4v10H8zM15 3v4h4M5 7v14h10\"/>";
const DOC_SVG: &str = "<path d=\"M6 3h8l4 4v14H6zM14 3v4h4M9 12h6M9 16h6\"/>";

const NAME: TextStyle = TextStyle { weight: 500, ..TextStyle::HEAD };
const SUB: TextStyle = TextStyle::CAP;
const CHIP: TextStyle = TextStyle { size_px: 12.5, line_height_px: 16.0, weight: 520, ..TextStyle::CALL };
const ITEM: TextStyle = TextStyle { weight: 450, ..TextStyle::CALL };
const STRONG: TextStyle = TextStyle { weight: 520, ..TextStyle::CALL };

#[must_use]
pub fn scaled(
    source: &[u8], (sw, sh): (i32, i32), (cx, cy, cw, ch): (i32, i32, i32, i32), (dw, dh): (i32, i32),
) -> Vec<u8> {
    let span = |at: i32, start: i32, from: i32, to: i32, end: i32| {
        let low = (start + at * from / to).clamp(0, end - 1);
        (low, (start + (at + 1) * from / to).clamp(low + 1, end))
    };
    let mut out = Vec::with_capacity((dw * dh * 4).max(0) as usize);
    for y in 0..dh {
        let (top, bottom) = span(y, cy, ch, dh, sh);
        for x in 0..dw {
            let (left, right) = span(x, cx, cw, dw, sw);
            let mut sums = [0_u32; 4];
            for row in top..bottom {
                let start = ((row * sw + left) * 4) as usize;
                for pixel in source[start..start + ((right - left) * 4) as usize].chunks_exact(4) {
                    for (sum, value) in sums.iter_mut().zip(pixel) {
                        *sum += u32::from(*value);
                    }
                }
            }
            let count = ((bottom - top) * (right - left)) as u32;
            out.extend(sums.map(|sum| ((sum + count / 2) / count) as u8));
        }
    }
    out
}

fn fitted((w, h): (u32, u32), scale: i32) -> (i32, i32) {
    let (w, h) = (f64::from(w), f64::from(h));
    let ratio = (f64::from(CARD_BODY_W * scale) / w).min(f64::from(CARD_BODY_H * scale) / h).min(1.0);
    (((w * ratio).round() as i32).max(1), ((h * ratio).round() as i32).max(1))
}

impl Picture {
    #[must_use]
    pub fn new(size: (u32, u32), pixels: &[u8]) -> Self {
        let shown = fitted(size, 2);
        let full = (size.0 as i32, size.1 as i32);
        let pixels = scaled(pixels, full, (0, 0, full.0, full.1), shown);
        Self { size, shown, pixels, thumb: RefCell::default() }
    }

    fn cover(&self, (w, h): (i32, i32)) -> (i32, i32, i32, i32) {
        let (sw, sh) = self.shown;
        if sw * h > sh * w {
            let width = (sh * w / h).max(1);
            ((sw - width) / 2, 0, width, sh)
        } else {
            let height = (sw * h / w).max(1);
            (0, (sh - height) / 2, sw, height)
        }
    }
}

fn draw_picture(c: &mut Canvas<'_>, theme: &TopbarTheme, picture: &Picture, rect: LocalRect, cover: bool) {
    let (w, h) = (rect.size.w * c.scale, rect.size.h * c.scale);
    let radius = R2.min(rect.size.w.min(rect.size.h) as f32 / 2.0) * c.scale as f32;
    let finished = |crop| {
        let pixels = scaled(&picture.pixels, picture.shown, crop, (w, h));
        let mut rounded = vec![0; pixels.len()];
        crate::paint::blit_rounded_backdrop(&mut rounded, w, h, radius, &pixels, w, h, (0, 0, w, h)).then_some(rounded)
    };
    c.fill(rect, theme.fill_2, R2);
    if cover {
        let mut thumb = picture.thumb.borrow_mut();
        if thumb.as_ref().is_none_or(|thumb| thumb.0 != (w, h)) {
            *thumb = finished(picture.cover((w, h))).map(|pixels| Box::new(((w, h), pixels)));
        }
        if let Some((_, pixels)) = thumb.as_deref() {
            c.blit(pixels, rect);
        }
    } else if let Some(pixels) = finished((0, 0, picture.shown.0, picture.shown.1)) {
        c.blit(&pixels, rect);
    }
    c.stroke(rect, 1.0, R2, theme.line_2);
}

fn flex(widths: &[i32], left: i32, total: i32, gap: i32) -> Vec<(i32, i32)> {
    let count = widths.len() as i32;
    let spare = (total - gap * (count - 1) - widths.iter().sum::<i32>()).max(0);
    let mut x = left;
    let place = |(index, width): (usize, &i32)| {
        let index = index as i32;
        let width = width + spare * (index + 1) / count - spare * index / count;
        let at = x;
        x += width + gap;
        (at, width)
    };
    widths.iter().enumerate().map(place).collect()
}

fn size_label(bytes: u64) -> String {
    let (amount, key) = match bytes as f64 / 1024.0 {
        kilo if kilo >= 1024.0 => (kilo / 1024.0, Key::ClipMegabytes),
        kilo => (kilo.max(1.0), Key::ClipKilobytes),
    };
    let amount =
        if amount < 10.0 && key == Key::ClipMegabytes { format!("{amount:.1}") } else { format!("{amount:.0}") };
    let amount = if crate::i18n::language() == crate::i18n::Lang::Uk { amount.replace('.', ",") } else { amount };
    t(key).replace("{n}", &amount)
}

fn now_unix() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |since| since.as_secs())
}

fn when(at: u64) -> String {
    let day_of = |secs: u64| i64::try_from(secs).ok().and_then(LocalDay::at_unix);
    let Some(then) = day_of(at) else {
        return String::new();
    };
    let falls_on = |secs: u64| day_of(secs).is_some_and(|day| (day.month0, day.day) == (then.month0, then.day));
    let now = now_unix();
    let day = if falls_on(now) {
        lowercase_first(t(Key::Today))
    } else if falls_on(now.saturating_sub(24 * 60 * 60)) {
        t(Key::Yesterday).to_string()
    } else {
        let lang = crate::i18n::language();
        match lang {
            crate::i18n::Lang::Uk => format!("{} {}", then.day, lang.month_of_date(then.month0)),
            crate::i18n::Lang::En => format!("{} {}", lang.month_of_date(then.month0), then.day),
        }
    };
    format!("{day}, {:02}:{:02}", then.minute_of_day / 60, then.minute_of_day % 60)
}

fn fitting(painter: &Painter, text: &str, style: &TextStyle, width: i32) -> usize {
    let ends: Vec<usize> = text.char_indices().skip(1).map(|(at, _)| at).chain([text.len()]).take(200).collect();
    let fits = ends.partition_point(|end| text_w(painter, &text[..*end], style) <= width);
    let end = ends[fits.saturating_sub(1)];
    if end == text.len() || text[end..].starts_with(char::is_whitespace) {
        return end;
    }
    text[..end].rfind(char::is_whitespace).filter(|at| !text[..*at].trim().is_empty()).unwrap_or(end)
}

const fn mono(style: TextStyle, on: bool) -> TextStyle {
    TextStyle { tabular: on, ..style }
}

#[derive(Debug)]
pub struct Card {
    of: (u64, u64),
    style: TextStyle,
    lines: Vec<String>,
    unread: Vec<String>,
    facts: Vec<(&'static str, String, bool)>,
}

impl Card {
    fn new(record: &Record) -> Self {
        let text = if matches!(record.kind, Kind::Text | Kind::Link) { record.text() } else { "" };
        let end = text.char_indices().nth(READ_CHARS).map_or(text.len(), |(at, _)| at);
        let paragraphs = text[..end].trim_matches('\n').lines().take(READ_LINES);
        let mut unread: Vec<String> = paragraphs.map(|line| line.trim_end().replace('\t', "    ")).collect();
        unread.reverse();
        let (of, style) = ((record.id, record.at), mono(TextStyle::CALL, record.mono));
        Self { of, style, lines: Vec::new(), unread, facts: facts(record) }
    }

    fn read(&mut self, painter: &Painter, lines: usize) {
        while self.lines.len() < lines.min(READ_LINES)
            && let Some(mut line) = self.unread.pop()
        {
            let end = if line.is_empty() { 0 } else { fitting(painter, &line, &self.style, CARD_BODY_W) };
            let rest = line.split_off(end);
            self.lines.push(line);
            if !rest.trim_start().is_empty() {
                self.unread.push(rest.trim_start().to_string());
            }
        }
    }

    fn total(&self) -> usize {
        let unread = self.unread.iter().map(|line| line.chars().count().div_ceil(LINE_CHARS).max(1));
        (self.lines.len() + unread.sum::<usize>()).min(READ_LINES)
    }

    fn limit(&self) -> f64 {
        self.total().saturating_sub(CARD_LINES) as f64 * f64::from(LINE_H)
    }
}

fn facts(record: &Record) -> Vec<(&'static str, String, bool)> {
    let mut facts = Vec::new();
    if let Kind::Colour(colour) = record.kind {
        let [b, g, r, _] = colour.to_buffer_bytes();
        facts.push(("HEX", format!("#{r:02X}{g:02X}{b:02X}"), true));
        facts.push(("RGB", format!("{r} {g} {b}"), true));
    }
    if !record.source.is_empty() {
        facts.push((t(Key::ClipFrom), record.source.clone(), false));
    }
    facts.push((t(Key::ClipWhen), when(record.at), false));
    match &record.kind {
        Kind::Text | Kind::Link => {
            let text = record.text();
            let chars = [Key::ClipCharOne, Key::ClipCharFew, Key::ClipCharMany];
            let mut length = plural(text.chars().count() as u64, chars);
            let lines = text.lines().count();
            if lines > 1 {
                length += ", ";
                length += &plural(lines as u64, [Key::ClipLineOne, Key::ClipLineFew, Key::ClipLineMany]);
            }
            facts.push((t(Key::ClipLength), length, false));
        }
        Kind::Image(picture) => {
            let bytes = record.offers.first().map_or(0, |(_, bytes)| bytes.len() as u64);
            facts.push((t(Key::ClipSize), format!("{}, {}", dimensions(picture), size_label(bytes)), false));
        }
        Kind::Files(files) => facts.push((t(Key::ClipCount), files.len().to_string(), false)),
        Kind::Colour(_) => {}
    }
    facts
}

fn dimensions(picture: &Picture) -> String {
    format!("{} \u{d7} {}", picture.size.0, picture.size.1)
}

struct Geometry {
    height: i32,
    field: LocalRect,
    chips_y: i32,
    notice: Option<LocalRect>,
    list: LocalRect,
    content: i32,
    headings: Vec<(String, i32)>,
    rows: Vec<(i32, i32)>,
    divider: i32,
    footer_y: i32,
    hint: LocalRect,
}

impl Geometry {
    fn limit(&self) -> i32 {
        (self.content - self.list.size.h).max(0)
    }

    fn offset(&self, history: &History) -> i32 {
        (history.scroll.round() as i32).clamp(0, self.limit())
    }

    fn row(&self, index: usize, offset: i32) -> Option<LocalRect> {
        let (y, h) = *self.rows.get(index)?;
        Some(local_rect(SP1, y - offset, WIDTH - SP1 * 2, h))
    }

    fn row_at(&self, history: &History, at: Point<f64, Logical>) -> Option<usize> {
        let inside = at - self.list.loc.to_f64();
        let offset = self.offset(history);
        self.list.to_f64().contains(at).then_some(())?;
        (0..self.rows.len()).find(|index| self.row(*index, offset).is_some_and(|row| row.to_f64().contains(inside)))
    }
}

const fn row_height(kind: &Kind) -> i32 {
    if matches!(kind, Kind::Image(_)) { IMAGE_ROW_H } else { ROW_H }
}

fn blank(history: &History) -> bool {
    history.is_empty() && !history.paused
}

fn geometry(history: &History) -> Geometry {
    let field = local_rect(SP3, SP3, WIDTH - SP3 * 2, FIELD_H);
    let chips_y = SP3 + FIELD_H + SP2;
    let mut top = chips_y + CHIP_H;
    let notice = history.paused.then(|| local_rect(SP3, top + SP2, WIDTH - SP3 * 2, NOTICE_H));
    if notice.is_some() {
        top += SP2 + NOTICE_H;
    }
    let mut content = 0;
    let mut headings = Vec::new();
    let mut rows = Vec::new();
    let mut section = None;
    let searching = !history.query().is_empty();
    for record in history.shown() {
        let next = !searching && record.pinned;
        if section != Some(next) {
            section = Some(next);
            let title = if searching {
                t(Key::PwFound).replace("{n}", &history.shown().len().to_string())
            } else {
                t(if next { Key::ClipPinned } else { Key::PwRecent }).to_string()
            };
            headings.push((title, content));
            content += HEADING_H;
        }
        let height = row_height(&record.kind);
        rows.push((content, height));
        content += height;
    }
    if rows.is_empty() {
        content = NOTHING_H;
    }
    let below = SP1 + 1 + SP1 + FOOTER_H + SP1 + HINT_H;
    let room = if history.room > 0 { history.room.min(MAX_H) } else { MAX_H };
    let list = local_rect(0, top, WIDTH, content.min((room - top - below).max(IMAGE_ROW_H)));
    let divider = top + list.size.h + SP1;
    let footer_y = divider + 1 + SP1;
    let hint = local_rect(0, footer_y + FOOTER_H + SP1, WIDTH, HINT_H);
    let height = if blank(history) { EMPTY_H } else { hint.loc.y + HINT_H };
    Geometry { height, field, chips_y, notice, list, content, headings, rows, divider, footer_y, hint }
}

impl History {
    pub fn step(&mut self, delta: isize) {
        let last = self.shown().len().saturating_sub(1);
        self.selected = self.selected.saturating_add_signed(delta).min(last);
        self.peek = true;
        self.reveal();
    }

    pub(super) fn reveal(&mut self) {
        let geometry = geometry(self);
        if let Some((y, h)) = geometry.rows.get(self.selected).copied() {
            let top = if self.selected == 0 { 0 } else { y };
            self.scroll = f64::from(geometry.offset(self).min(top).max(y + h - geometry.list.size.h));
        }
    }

    fn peeked(&self) -> Option<&Record> {
        self.current().filter(|_| self.peek && !blank(self))
    }

    fn measure(&mut self, painter: &Painter) {
        let of = self.peeked().map(|record| (record.id, record.at));
        if of != self.card.as_ref().map(|card| card.of) {
            self.card_scroll = 0.0;
            self.card = self.peeked().map(Card::new);
        }
        if let Some(card) = &mut self.card {
            card.read(painter, (self.card_scroll / f64::from(LINE_H)) as usize + CARD_LINES * 2);
            self.card_scroll = self.card_scroll.min(card.limit());
        }
    }

    fn card_first(&self) -> usize {
        let hidden = self.card.as_ref().map_or(0, |card| card.lines.len().saturating_sub(CARD_LINES));
        ((self.card_scroll / f64::from(LINE_H)).round() as usize).min(hidden)
    }
}

struct CardGeometry {
    height: i32,
    body: LocalRect,
    facts_y: i32,
    divider: i32,
    buttons: Vec<(Control, LocalRect)>,
}

fn also(record: &Record) -> Option<&'static str> {
    match record.kind {
        Kind::Text => record.formatted().then(|| t(Key::ClipPlain)),
        Kind::Link | Kind::Image(_) => Some(t(Key::ShotOpen)),
        Kind::Files(_) => Some(t(Key::ClipOpenFolder)),
        Kind::Colour(_) => None,
    }
}

const COPY_CAP: &str = "\u{21b5}";
const ALSO_CAP: &str = "\u{21e7}\u{21b5}";

fn card_geometry(painter: &Painter, record: &Record, card: &Card) -> CardGeometry {
    let body_h = match &record.kind {
        Kind::Text | Kind::Link => card.lines.len().clamp(1, CARD_LINES) as i32 * LINE_H,
        Kind::Colour(_) => SWATCH_H,
        Kind::Image(picture) => fitted(picture.size, 1).1.max(FILE_H),
        Kind::Files(files) => files.len().min(CARD_FILES) as i32 * FILE_H,
    };
    let body = local_rect(SP3, SP3, CARD_BODY_W, body_h);
    let facts_y = SP3 + body_h + SP3 - 1;
    let count = card.facts.len() as i32;
    let divider = facts_y + count * FACT_H + (count - 1) * SP1 + SP3 - 1;
    let labels: Vec<(Control, &str, &str)> = [(Control::Copy, t(Key::ClipCopy), COPY_CAP)]
        .into_iter()
        .chain(also(record).map(|label| (Control::Also, label, ALSO_CAP)))
        .collect();
    let widths: Vec<i32> = labels
        .iter()
        .map(|(_, label, cap)| 10 + text_w(painter, label, &ITEM) + SP2 + keycap_width(painter, cap) + 10)
        .collect();
    let y = divider + 1 + SP1;
    let buttons = labels
        .iter()
        .zip(flex(&widths, SP1, CARD_W - SP1 * 2, SP1))
        .map(|((control, _, _), (x, w))| (*control, local_rect(x, y, w, FOOTER_H)))
        .collect();
    CardGeometry { height: y + FOOTER_H + SP1 + 1, body, facts_y, divider, buttons }
}

pub(super) const fn layer_radius(control: Control) -> Option<f32> {
    match control {
        Control::Field | Control::Row(_) => None,
        _ => Some(R2),
    }
}

const fn filter_name(filter: Filter) -> Key {
    match filter {
        Filter::All => Key::ClipAll,
        Filter::Text => Key::ClipText,
        Filter::Links => Key::ClipLinks,
        Filter::Images => Key::ClipImages,
        Filter::Files => Key::ClipFiles,
    }
}

fn chips(painter: &Painter, y: i32) -> Vec<(Filter, LocalRect)> {
    let widths = Filter::ALL.map(|filter| text_w(painter, t(filter_name(filter)), &CHIP) + 12);
    let placed = flex(&widths, SP3, WIDTH - SP3 * 2, CHIP_GAP);
    Filter::ALL.into_iter().zip(placed).map(|(filter, (x, w))| (filter, local_rect(x, y, w, CHIP_H))).collect()
}

fn wipe_rect(field: LocalRect) -> LocalRect {
    local_rect(field.loc.x + field.size.w - 5 - 24, field.loc.y + 5, 24, 24)
}

fn tools(row: LocalRect) -> (LocalRect, LocalRect) {
    let y = row.loc.y + (row.size.h - TOOL) / 2;
    let drop = local_rect(row.loc.x + row.size.w - SP2 - TOOL, y, TOOL, TOOL);
    (local_rect(drop.loc.x - 2 - TOOL, y, TOOL, TOOL), drop)
}

fn halves(y: i32) -> [LocalRect; 2] {
    let half = (WIDTH - SP1 * 3) / 2;
    [local_rect(SP1, y, half, FOOTER_H), local_rect(SP1 * 2 + half, y, half, FOOTER_H)]
}

fn answers(painter: &Painter, y: i32) -> (LocalRect, LocalRect) {
    let erase_w = text_w(painter, t(Key::ClipErase), &STRONG) + 28;
    let keep_w = text_w(painter, t(Key::ClipKeep), &STRONG) + 20;
    let erase = local_rect(WIDTH - SP1 - erase_w, y, erase_w, FOOTER_H);
    (local_rect(erase.loc.x - SP1 - keep_w, y, keep_w, FOOTER_H), erase)
}

fn panel_slots(painter: &Painter, history: &History, geometry: &Geometry) -> Vec<(Control, LocalRect)> {
    if blank(history) {
        return Vec::new();
    }
    let mut slots = Vec::new();
    if !history.field.is_empty() {
        slots.push((Control::Wipe, wipe_rect(geometry.field)));
    }
    slots.push((Control::Field, geometry.field));
    slots.extend(chips(painter, geometry.chips_y).into_iter().map(|(filter, rect)| (Control::Filter(filter), rect)));
    let offset = geometry.offset(history);
    let mut push = |control: Control, rect: LocalRect| {
        let placed = Rectangle::new(rect.loc + geometry.list.loc, rect.size);
        slots.extend(placed.intersection(geometry.list).map(|seen| (control, seen)));
    };
    for index in 0..geometry.rows.len() {
        let Some(row) = geometry.row(index, offset) else {
            continue;
        };
        let position = index as u16;
        if index == history.selected {
            let (pin, drop) = tools(row);
            push(Control::Pin(position), pin);
            push(Control::Drop(position), drop);
        }
        push(Control::Row(position), row);
    }
    if history.asking {
        let (keep, erase) = answers(painter, geometry.footer_y);
        slots.extend([(Control::Keep, keep), (Control::Erase, erase)]);
    } else {
        let [pause, clear] = halves(geometry.footer_y);
        slots.push((Control::Pause, pause));
        slots.extend((history.loose() > 0).then_some((Control::Clear, clear)));
    }
    slots
}

pub(super) type PanelKey = (u64, u64);

impl Topbar {
    #[must_use]
    pub const fn clipboard(&self) -> &History {
        &self.clipboard
    }

    pub const fn clipboard_mut(&mut self) -> &mut History {
        self.touch();
        self.clipboard.rev = self.clipboard.rev.wrapping_add(1);
        &mut self.clipboard
    }

    pub(super) fn layout_clipboard_popup(
        &mut self, painter: &Painter, slots: &[(Slot, Rectangle<i32, Logical>)], output: Rectangle<i32, Logical>,
        strip_y: i32, popup_slots: &mut Vec<(Slot, Rectangle<i32, Logical>)>,
    ) -> Option<Rectangle<i32, Logical>> {
        self.clipboard_rect = None;
        self.clipboard_card_rect = None;
        if self.shown_popup()? != OpenPopup::Clipboard {
            return None;
        }
        let toggle = Slot::Clipboard(Control::Toggle);
        let anchor = slots.iter().find(|(slot, _)| *slot == toggle).map(|(_, rect)| *rect)?;
        self.clipboard.room = output.size.h - HEIGHT - POPUP_GAP - PAD_X;
        self.clipboard.measure(painter);
        let history = &self.clipboard;
        let origin = place(anchor, output, strip_y);
        let geometry = geometry(history);
        let mut push = |origin: Point<i32, Logical>, (control, rect): (Control, LocalRect)| {
            popup_slots.push((Slot::Clipboard(control), Rectangle::new(rect.loc + origin, rect.size)));
        };
        for slot in panel_slots(painter, history, &geometry) {
            push(origin, slot);
        }
        if let (Some(record), Some(card)) = (history.peeked(), &history.card) {
            let layout = card_geometry(painter, record, card);
            let card_origin = Point::from((origin.x - CARD_W - SP2, origin.y));
            for slot in layout.buttons {
                push(card_origin, slot);
            }
            self.clipboard_card_rect = Some(Rectangle::new(card_origin, Size::from((CARD_W, layout.height))));
        }
        let rect = Rectangle::new(origin, Size::from((WIDTH, geometry.height)));
        self.clipboard_rect = Some(rect);
        Some(rect)
    }

    #[must_use]
    pub(super) fn clipboard_mask(&self) -> Vec<LocalRect> {
        if self.shown_popup() != Some(OpenPopup::Clipboard) {
            return Vec::new();
        }
        self.clipboard_rect.into_iter().chain(self.clipboard_card_rect).collect()
    }

    pub(super) fn hover_clipboard(&mut self, slot: Option<Slot>) {
        let Some(Slot::Clipboard(Control::Row(index) | Control::Pin(index) | Control::Drop(index))) = slot else {
            return;
        };
        let index = usize::from(index);
        if self.clipboard.selected != index || !self.clipboard.peek {
            let history = self.clipboard_mut();
            history.selected = index;
            history.peek = true;
        }
    }

    pub fn scroll_clipboard(&mut self, delta: ScrollDelta, pos: Point<f64, Logical>) -> Option<bool> {
        if self.open_popup() != Some(OpenPopup::Clipboard) {
            return None;
        }
        let over = |rect: &LocalRect| rect.to_f64().contains(pos);
        let on_card = self.clipboard_card_rect.is_some_and(|card| over(&card));
        let panel = self.clipboard_rect.filter(|panel| on_card || over(panel))?;
        let travel = match delta {
            ScrollDelta::Wheel(v120) => v120 / glide_shell::scroll::WHEEL_CLICK_V120 * NOTCH,
            ScrollDelta::Continuous(distance) => distance,
            ScrollDelta::Stop => return Some(false),
        };
        if on_card {
            let limit = self.clipboard.card.as_ref().map_or(0.0, Card::limit);
            let history = self.clipboard_mut();
            history.card_scroll = (history.card_scroll + travel).clamp(0.0, limit);
            return Some(limit > 0.0);
        }
        let geometry = geometry(&self.clipboard);
        let limit = f64::from(geometry.limit());
        if limit <= 0.0 {
            return Some(false);
        }
        let history = self.clipboard_mut();
        history.scroll = (history.scroll.min(limit) + travel).clamp(0.0, limit);
        if let Some(row) = geometry.row_at(history, pos - panel.loc.to_f64()) {
            history.selected = row;
        }
        self.set_hover(None);
        Some(true)
    }
}

pub(super) fn draw_applet(c: &mut Canvas<'_>, theme: &TopbarTheme, (copied, paused): (bool, bool), x: i32, fg: Color) {
    let cell = local_rect(x, 0, APPLET_W, BUTTON_HEIGHT);
    let side = super::status::ICON;
    if copied {
        icon(c, DONE_SVG, side, cell, theme.label);
        return;
    }
    let ink = if paused && fg == theme.muted { theme.faint } else { fg };
    icon(c, CLIP_SVG, side, cell, ink);
    if paused {
        let dot = local_rect(x + APPLET_W - 3 - BADGE, BUTTON_HEIGHT - 4 - BADGE, BADGE, BADGE);
        c.fill(local_rect(dot.loc.x - 1, dot.loc.y - 1, BADGE + 2, BADGE + 2), theme.background, R_ROUND);
        c.fill(dot, theme.faint, R_ROUND);
    }
}

pub(super) fn push_popup<R>(
    topbar: &mut Topbar, renderer: &mut R, painter: &Painter, icons: &mut crate::icon::IconLoader, scale: Scale<f64>,
    output_scale: i32, elements: &mut Vec<MemoryRenderBufferRenderElement<R>>,
) where
    R: ShellRenderer,
{
    if topbar.shown_popup() != Some(OpenPopup::Clipboard) {
        return;
    }
    let Some(rect) = topbar.popup_rect else {
        return;
    };
    let reveal = topbar.popup_progress();
    let key: PanelKey = (topbar.clipboard.rev, now_unix() / 60);
    if let Some(card) = topbar.clipboard_card_rect
        && let Some(buffer) = topbar.clipboard_card_cache.resolve(key, output_scale, || {
            paint_card(painter, &topbar.theme, &topbar.clipboard, card.size, output_scale).map(|canvas| canvas.finish())
        })
    {
        push_popup_buffer(renderer, buffer, card, card, reveal, scale, elements);
        push_popup_shadow(topbar, renderer, card, reveal, scale, output_scale, elements);
    }
    let Some(buffer) = topbar.clipboard_cache.resolve(key, output_scale, || {
        draw_panel(painter, &topbar.theme, &topbar.clipboard, rect.size, output_scale, Some(icons))
    }) else {
        return;
    };
    push_popup_buffer(renderer, buffer, rect, rect, reveal, scale, elements);
    push_popup_shadow(topbar, renderer, rect, reveal, scale, output_scale, elements);
}

fn draw_panel(
    painter: &Painter, theme: &TopbarTheme, history: &History, size: Size<i32, Logical>, scale: i32,
    icons: Option<&mut crate::icon::IconLoader>,
) -> Option<MemoryRenderBuffer> {
    paint_panel(painter, theme, history, size, scale, icons).map(|canvas| canvas.finish())
}

const fn band(rect: LocalRect) -> (i32, i32, i32, i32) {
    (rect.loc.x, rect.loc.x + rect.size.w, rect.loc.y, rect.loc.y + rect.size.h)
}

#[derive(Debug, PartialEq, Eq)]
struct Span {
    text: String,
    weight: u16,
    soft: bool,
}

fn spans(record: &Record, query: &str) -> Vec<Span> {
    let title = record.title.as_str();
    let span = |text: &str, weight: u16, soft: bool| Span { text: text.to_string(), weight, soft };
    let starts: Vec<usize> = title.char_indices().map(|(at, _)| at).collect();
    let (lowered, mut next) = (title.to_lowercase(), 0);
    let mut found = title.chars().map(|char| {
        let at = next;
        next += char.to_lowercase().map(char::len_utf8).sum::<usize>();
        lowered.get(at..).is_some_and(|rest| rest.starts_with(query))
    });
    if !query.is_empty()
        && let Some(first) = found.position(|found| found)
    {
        let at = |index: usize| starts.get(index).copied().unwrap_or(title.len());
        let from = if first > 24 { first - 16 } else { 0 };
        let end = first + query.chars().count();
        let lead = if from > 0 { "\u{2026}" } else { "" };
        return vec![
            span(&format!("{lead}{}", &title[at(from)..at(first)]), NAME.weight, false),
            span(&title[at(first)..at(end)], 760, false),
            span(&title[at(end)..], NAME.weight, false),
        ];
    }
    match title.find('/').filter(|_| record.kind == Kind::Link) {
        Some(host) => vec![span(&title[..host], NAME.weight, false), span(&title[host..], 450, true)],
        None => vec![span(title, NAME.weight, false)],
    }
}

fn draw_tile(c: &mut Canvas<'_>, theme: &TopbarTheme, record: &Record, row: LocalRect) -> i32 {
    let x = row.loc.x + 10;
    if let Kind::Image(picture) = &record.kind {
        let rect = local_rect(x, row.loc.y + (row.size.h - THUMB.1) / 2, THUMB.0, THUMB.1);
        draw_picture(c, theme, picture, rect, true);
        return x + THUMB.0;
    }
    let tile = local_rect(x, row.loc.y + (row.size.h - TILE) / 2, TILE, TILE);
    match &record.kind {
        Kind::Colour(colour) => {
            c.fill(tile, *colour, R2);
            c.stroke(tile, 1.0, R2, theme.line_2);
        }
        Kind::Files(_) => {
            c.fill(tile, theme.fill_2, R2);
            icon(c, FILES_SVG, 18, tile, theme.focus_line);
        }
        _ => {
            let side = TILE * c.scale;
            let pixels = c.icons.as_deref_mut().and_then(|icons| icons.load(&record.app, side)).map(<[u8]>::to_vec);
            if let Some(pixels) = pixels {
                c.blit_square(&pixels, TILE, (tile.loc.x, tile.loc.y));
            } else {
                c.fill(tile, theme.fill_2, R2);
                icon(c, DOC_SVG, 18, tile, theme.muted);
            }
        }
    }
    x + TILE
}

fn sub_line(record: &Record) -> String {
    let about = match &record.kind {
        Kind::Image(picture) => dimensions(picture),
        _ => record.source.clone(),
    };
    let age = if record.pinned {
        t(Key::ClipPinnedMark).to_string()
    } else {
        crate::i18n::elapsed_label(now_unix().saturating_sub(record.at))
    };
    if about.is_empty() { age } else { format!("{about} \u{b7} {age}") }
}

fn draw_row(
    c: &mut Canvas<'_>, painter: &Painter, theme: &TopbarTheme, record: &Record, row: LocalRect, query: &str,
    selected: bool,
) {
    let mut right = row.loc.x + row.size.w - SP3;
    if selected {
        c.fill(row, theme.fill_2, R2);
        let (pin, drop) = tools(row);
        icon(c, PIN_SVG, 16, pin, if record.pinned { theme.focus_line } else { theme.muted });
        icon(c, DROP_SVG, 16, drop, theme.muted);
        right = pin.loc.x - SP1;
    }
    let left = draw_tile(c, theme, record, row) + SP3;
    let top = row.loc.y + (row.size.h - 36) / 2;
    let fixed = record.mono || matches!(record.kind, Kind::Colour(_));
    let mut x = left;
    for span in spans(record, query) {
        if x >= right {
            break;
        }
        let style = TextStyle { weight: span.weight, tabular: fixed, ..NAME };
        let ink = if span.soft { theme.muted } else { theme.label };
        c.text(painter, (x, right, top, top + 20), TextAlign::Left, &span.text, ink, &style);
        x += text_w(painter, &span.text, &style);
    }
    c.text(painter, (left, right, top + 20, top + 36), TextAlign::Left, &sub_line(record), theme.muted, &SUB);
}

fn draw_list(
    painter: &Painter, theme: &TopbarTheme, history: &History, geometry: &Geometry, scale: i32,
    icons: Option<&mut crate::icon::IconLoader>,
) -> Option<Canvas<'static>> {
    let (width, height) = (geometry.list.size.w, geometry.list.size.h);
    let mut c = Canvas::new(width, height, scale)?.with_icons(icons);
    let offset = geometry.offset(history);
    for (title, y) in &geometry.headings {
        let y = y - offset;
        c.text(painter, (14, WIDTH - SP3, y + 8, y + 22), TextAlign::Left, title, theme.faint, &TextStyle::MICRO);
    }
    let query = history.query();
    for (index, record) in history.shown().enumerate() {
        let row = geometry.row(index, offset).filter(|row| row.loc.y < height && row.loc.y + row.size.h > 0);
        if let Some(row) = row {
            draw_row(&mut c, painter, theme, record, row, &query, index == history.selected);
        }
    }
    if history.shown().len() == 0 {
        let typed = history.field.text().trim();
        let says = if typed.is_empty() {
            t(Key::ClipNoneOfKind).to_string()
        } else {
            t(Key::ClipNotFound).replace("{q}", typed)
        };
        c.text(painter, (14, WIDTH - 14, SP3, SP3 + LINE_H), TextAlign::Left, &says, theme.muted, &TextStyle::CALL);
    }
    let limit = geometry.limit();
    if limit > 0 {
        let thumb = (height * height / geometry.content).max(SP4);
        let y = (height - thumb) * offset / limit;
        c.fill(local_rect(width - SCROLL_W - 1, y, SCROLL_W, thumb), theme.track, R_ROUND);
    }
    Some(Canvas { buf: c.buf, w: c.w, h: c.h, scale, icons: None })
}

fn draw_blank(c: &mut Canvas<'_>, painter: &Painter, theme: &TopbarTheme) {
    let tile = local_rect((WIDTH - 40) / 2, 32, 40, 40);
    c.fill(tile, theme.fill_2, R2);
    icon(c, CLIP_SVG, 20, tile, theme.muted);
    let (left, right) = (EMPTY_PAD, WIDTH - EMPTY_PAD);
    let heading = t(Key::ClipEmptyTitle);
    c.text(painter, (left, right, 84, 104), TextAlign::Center, heading, theme.label, &TextStyle::HEAD);
    let lines = crate::notifications::wrap_lines(painter, t(Key::ClipEmptyBody), &TextStyle::CALL, right - left, 4);
    for (index, line) in lines.iter().enumerate() {
        let y = 108 + index as i32 * LINE_H;
        c.text(painter, (left, right, y, y + LINE_H), TextAlign::Center, line, theme.muted, &TextStyle::CALL);
    }
}

fn draw_footer(c: &mut Canvas<'_>, painter: &Painter, theme: &TopbarTheme, history: &History, y: i32) {
    if history.asking {
        let (keep, erase) = answers(painter, y);
        let right = keep.loc.x - SP2;
        let asks = plural(history.loose() as u64, [Key::ClipAskOne, Key::ClipAskFew, Key::ClipAskMany]);
        c.text(painter, (14, right, y, y + 17), TextAlign::Left, &asks, theme.label, &ITEM);
        c.text(painter, (14, right, y + 17, y + 33), TextAlign::Left, t(Key::ClipAskPinned), theme.muted, &SUB);
        c.text_in(painter, keep, TextAlign::Center, t(Key::ClipKeep), theme.label, &STRONG);
        c.fill(erase, theme.danger, R2);
        c.text_in(painter, erase, TextAlign::Center, t(Key::ClipErase), theme.view_bg, &STRONG);
        return;
    }
    let [pause, clear] = halves(y);
    let (body, label, ink, glyph) = if history.paused {
        c.fill(pause, theme.active_soft, R2);
        (PLAY_SVG, Key::ClipResume, theme.active_soft_label, theme.active_soft_label)
    } else {
        (PAUSE_SVG, Key::ClipPause, theme.label, theme.muted)
    };
    let (clear_ink, clear_glyph) =
        if history.loose() > 0 { (theme.label, theme.muted) } else { (theme.faint, theme.faint) };
    for (rect, body, label, ink, glyph) in
        [(pause, body, label, ink, glyph), (clear, TRASH_SVG, Key::ClipClear, clear_ink, clear_glyph)]
    {
        icon(c, body, 16, local_rect(rect.loc.x + 10, rect.loc.y, 16, rect.size.h), glyph);
        let (left, right, top, bottom) = band(rect);
        c.text(painter, (left + 34, right - SP1, top, bottom), TextAlign::Left, t(label), ink, &ITEM);
    }
}

fn paint_panel(
    painter: &Painter, theme: &TopbarTheme, history: &History, size: Size<i32, Logical>, scale: i32,
    icons: Option<&mut crate::icon::IconLoader>,
) -> Option<Canvas<'static>> {
    let mut c = Canvas::popover((size.w, size.h), scale, R3, theme.popover_bg, theme.border)?;
    if blank(history) {
        draw_blank(&mut c, painter, theme);
        return Some(c);
    }
    let geometry = geometry(history);
    let field = geometry.field;
    let mut right = field.loc.x + field.size.w - 10;
    if !history.field.is_empty() {
        right = wipe_rect(field).loc.x - SP1;
    }
    draw_search(&mut c, painter, theme, &history.field, t(Key::ClipSearch), field, right);
    if !history.field.is_empty() {
        icon(&mut c, DROP_SVG, 14, wipe_rect(field), theme.muted);
    }
    for (filter, rect) in chips(painter, geometry.chips_y) {
        let on = filter == history.filter;
        if on {
            c.fill(rect, theme.segment_active, R2);
        }
        let ink = if on { theme.label } else { theme.muted };
        c.text_in(painter, rect, TextAlign::Center, t(filter_name(filter)), ink, &CHIP);
    }
    if let Some(notice) = geometry.notice {
        c.fill(notice, theme.track_soft, R2);
        icon(&mut c, PAUSE_SVG, 16, local_rect(notice.loc.x + 10, notice.loc.y + SP2, 16, 16), theme.muted);
        let left = notice.loc.x + 34;
        let right = notice.loc.x + notice.size.w - 10;
        let lines = crate::notifications::wrap_lines(painter, t(Key::ClipPausedNote), &SUB, right - left, 2);
        for (index, line) in lines.iter().enumerate() {
            let y = notice.loc.y + SP2 + index as i32 * FACT_H;
            c.text(painter, (left, right, y, y + FACT_H), TextAlign::Left, line, theme.label, &SUB);
        }
    }
    let list = draw_list(painter, theme, history, &geometry, scale, icons)?;
    c.blit(&list.buf, geometry.list);
    c.fill(local_rect(0, geometry.divider, WIDTH, 1), theme.line, 0.0);
    draw_footer(&mut c, painter, theme, history, geometry.footer_y);
    let hint = geometry.hint;
    let mut base = Canvas::new(hint.size.w, hint.size.h, scale)?;
    let corners = [false, false, true, true];
    Painter::fill_panel_background(&mut base.buf, base.w, base.h, scale, theme.track_soft, R3, corners);
    c.blit(&base.buf, hint);
    let mut x = SP3 + 2;
    for (cap, key) in [(COPY_CAP, Key::ClipHintCopy), ("\u{2192}", Key::ClipHintPeek), ("Del", Key::ClipHintDrop)] {
        x += keycap(&mut c, painter, theme, cap, x, hint.loc.y + HINT_H / 2) + 6;
        let label_w = text_w(painter, t(key), &SUB);
        let (_, _, top, bottom) = band(hint);
        c.text(painter, (x, x + label_w, top, bottom), TextAlign::Left, t(key), theme.muted, &SUB);
        x += label_w + 14;
    }
    Some(c)
}

fn draw_files(c: &mut Canvas<'_>, painter: &Painter, theme: &TopbarTheme, files: &[File], body: LocalRect) {
    let (left, right) = (body.loc.x, body.loc.x + body.size.w);
    let listed = if files.len() > CARD_FILES { CARD_FILES - 1 } else { files.len() };
    for (index, file) in files.iter().take(listed).enumerate() {
        let y = body.loc.y + index as i32 * FILE_H;
        icon(c, DOC_SVG, 16, local_rect(left, y, 16, FILE_H), theme.focus_line);
        let size = file.size.map(size_label).unwrap_or_default();
        let size_w = text_w(painter, &size, &SUB);
        c.text(painter, (right - size_w, right, y, y + FILE_H), TextAlign::Left, &size, theme.muted, &SUB);
        let name = (left + 16 + SP2, right - size_w - SP2, y, y + FILE_H);
        c.text(painter, name, TextAlign::Left, &file.name(), theme.label, &TextStyle::CALL);
    }
    if files.len() > listed {
        let y = body.loc.y + listed as i32 * FILE_H;
        let more = t(Key::ClipMore).replace("{n}", &(files.len() - listed).to_string());
        c.text(painter, (left + 24, right, y, y + FILE_H), TextAlign::Left, &more, theme.muted, &TextStyle::CALL);
    }
}

fn paint_card(
    painter: &Painter, theme: &TopbarTheme, history: &History, size: Size<i32, Logical>, scale: i32,
) -> Option<Canvas<'static>> {
    let (record, card) = (history.peeked()?, history.card.as_ref()?);
    let mut c = Canvas::popover((size.w, size.h), scale, R3, theme.popover_bg, theme.border)?;
    let layout = card_geometry(painter, record, card);
    let body = layout.body;
    match &record.kind {
        Kind::Text | Kind::Link => {
            let style = mono(TextStyle::CALL, record.mono);
            let first = history.card_first();
            for (index, line) in card.lines.iter().skip(first).take(CARD_LINES).enumerate() {
                let y = body.loc.y + index as i32 * LINE_H;
                let line_band = (body.loc.x, CARD_W - SP2, y, y + LINE_H);
                c.text(painter, line_band, TextAlign::Left, line, theme.label, &style);
            }
            let hidden = card.total().saturating_sub(CARD_LINES) as i32;
            if hidden > 0 {
                let thumb = (body.size.h * CARD_LINES as i32 / card.total() as i32).max(SP4);
                let y = body.loc.y + (body.size.h - thumb) * first as i32 / hidden;
                c.fill(local_rect(CARD_W - SCROLL_W - 3, y, SCROLL_W, thumb), theme.track, R_ROUND);
            }
        }
        Kind::Colour(colour) => {
            c.fill(body, *colour, R2);
            c.stroke(body, 1.0, R2, theme.line_2);
        }
        Kind::Image(picture) => {
            let (w, h) = fitted(picture.size, 1);
            let at = (body.loc.x + (body.size.w - w) / 2, body.loc.y + (body.size.h - h) / 2);
            draw_picture(&mut c, theme, picture, local_rect(at.0, at.1, w, h), false);
        }
        Kind::Files(files) => draw_files(&mut c, painter, theme, files, body),
    }
    for (index, (label, value, fixed)) in card.facts.iter().enumerate() {
        let y = layout.facts_y + index as i32 * (FACT_H + SP1);
        c.text(painter, (SP3, SP3 + FACT_LABEL_W, y, y + FACT_H), TextAlign::Left, label, theme.muted, &SUB);
        let value_band = (SP3 + FACT_LABEL_W, CARD_W - SP3, y, y + FACT_H);
        c.text(painter, value_band, TextAlign::Left, value, theme.label, &mono(SUB, *fixed));
    }
    c.fill(local_rect(0, layout.divider, CARD_W, 1), theme.line, 0.0);
    for (control, rect) in &layout.buttons {
        let (label, cap) = match control {
            Control::Copy => (t(Key::ClipCopy), COPY_CAP),
            _ => (also(record).unwrap_or_default(), ALSO_CAP),
        };
        let (left, right, top, bottom) = band(*rect);
        c.text(painter, (left + 10, right, top, bottom), TextAlign::Left, label, theme.label, &ITEM);
        let cap_x = right - 10 - keycap_width(painter, cap);
        keycap(&mut c, painter, theme, cap, cap_x, rect.loc.y + FOOTER_H / 2);
    }
    Some(c)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::clipboard::tests::record;
    use glide_theme::{Accent, Appearance, Tokens};

    fn painter() -> Painter {
        Painter::new(14.0, None)
    }

    fn with(texts: usize) -> History {
        let mut history = History::default();
        for index in 0..texts {
            history.add(record(Kind::Text, &format!("text {index}")));
        }
        history.open();
        history
    }

    #[test]
    fn a_long_history_scrolls_inside_the_height_limit() {
        let mut history = with(3);
        assert_eq!(geometry(&history).limit(), 0);
        history = with(40);
        let long = geometry(&history);
        assert_eq!(long.height, MAX_H);
        assert!(long.limit() > 0);
        history.room = 400;
        assert_eq!(geometry(&history).height, 400);
    }

    #[test]
    fn stepping_keeps_the_selected_row_in_sight_and_stops_at_the_ends() {
        let mut history = with(40);
        history.step(-1);
        assert_eq!(history.selected, 0);
        for _ in 0..60 {
            history.step(1);
            let geometry = geometry(&history);
            let row = geometry.row(history.selected, geometry.offset(&history)).expect("row");
            assert!(row.loc.y >= 0 && row.loc.y + row.size.h <= geometry.list.size.h, "{row:?}");
        }
        assert_eq!(history.selected, 39);
    }

    #[test]
    fn rows_scrolled_out_take_no_clicks_and_the_buttons_come_before_their_row() {
        let painter = painter();
        let mut history = with(40);
        history.step(20);
        let geometry = geometry(&history);
        let slots = panel_slots(&painter, &history, &geometry);
        for (control, rect) in &slots {
            if matches!(control, Control::Row(_) | Control::Pin(_) | Control::Drop(_)) {
                assert!(geometry.list.contains_rect(*rect), "{control:?} {rect:?}");
            }
        }
        let place = |wanted| slots.iter().position(|(control, _)| *control == wanted).expect("slot");
        assert!(place(Control::Pin(20)) < place(Control::Row(20)));
        assert!(!slots.iter().any(|(control, _)| *control == Control::Row(0)));
    }

    #[test]
    fn a_paused_empty_history_still_offers_to_resume() {
        let painter = painter();
        let mut history = History::default();
        assert!(panel_slots(&painter, &history, &geometry(&history)).is_empty());
        history.paused = true;
        let slots = panel_slots(&painter, &history, &geometry(&history));
        assert!(slots.iter().any(|(control, _)| *control == Control::Pause));
    }

    #[test]
    fn wrapping_keeps_indents_blank_lines_and_every_character() {
        let painter = painter();
        let text = format!("fn main() {{\n\tcall();\n\n}}\n{}", "x".repeat(300));
        let read = |text: &str| {
            let mut card = Card::new(&record(Kind::Text, text));
            card.read(&painter, READ_LINES);
            assert!(card.unread.is_empty() && card.total() == card.lines.len());
            card.lines
        };
        let lines = read(&text);
        assert_eq!(lines[..4], ["fn main() {", "    call();", "", "}"]);
        assert_eq!(lines[4..].concat(), "x".repeat(300));
        assert!(lines.iter().all(|line| text_w(&painter, line, &TextStyle::CALL) <= CARD_BODY_W));
        let words = read(&"слово ".repeat(40));
        assert!(words.len() > 1 && words.iter().all(|line| line.split(' ').all(|word| word == "слово")), "{words:?}");
    }

    #[test]
    fn a_long_text_is_wrapped_only_as_far_as_the_card_was_scrolled() {
        let painter = painter();
        let words: Vec<String> = (0..1500).map(|index| format!("word{index}")).collect();
        let mut history = History::default();
        history.add(record(Kind::Text, &words.join(" ")));
        history.open();
        history.peek = true;
        history.measure(&painter);
        let wrapped = |history: &History| history.card.as_ref().map_or(0, |card| card.lines.len());
        assert_eq!(wrapped(&history), CARD_LINES * 2, "the visible part and as much again");
        let mut last = 0;
        while history.card.as_ref().is_some_and(|card| history.card_scroll < card.limit()) {
            history.card_scroll += NOTCH;
            history.measure(&painter);
            assert!(history.card_first() > last, "every notch moves the text");
            last = history.card_first();
        }
        let card = history.card.as_ref().expect("a card");
        assert!(card.unread.is_empty() && last + CARD_LINES == card.lines.len(), "the end can be reached");
        assert_eq!(card.lines.concat().split_whitespace().collect::<String>(), words.concat());
    }

    #[test]
    fn a_match_is_bold_and_a_far_one_is_brought_into_view() {
        let near = spans(&record(Kind::Text, "Кошторис оновлено"), "кошт");
        assert_eq!((near[1].text.as_str(), near[1].weight), ("Кошт", 760));
        let far = spans(&record(Kind::Text, &format!("{}ціль тут", "а".repeat(60))), "ціль");
        assert_eq!(far[0].text, format!("\u{2026}{}", "а".repeat(16)));
        assert_eq!((far[1].text.as_str(), far[2].text.as_str()), ("ціль", " тут"));
        let link = spans(&record(Kind::Link, "glide.example/docs"), "");
        assert_eq!((link[0].text.as_str(), link[1].text.as_str(), link[1].soft), ("glide.example", "/docs", true));
    }

    #[test]
    fn shrinking_a_picture_averages_its_pixels_and_keeps_the_shape() {
        let pixels: Vec<u8> = [[0, 0, 0, 255], [200, 100, 50, 255]].concat().repeat(4);
        assert_eq!(scaled(&pixels, (2, 4), (0, 0, 2, 4), (1, 2)), [100, 50, 25, 255, 100, 50, 25, 255]);
        let wide = Picture::new((1920, 1080), &vec![9; 1920 * 1080 * 4]);
        assert_eq!(wide.shown, (592, 333));
        assert_eq!(wide.pixels.len(), 592 * 333 * 4);
        assert_eq!(Picture::new((16, 16), &[9; 16 * 16 * 4]).shown, (16, 16), "a small picture is not blown up");
        assert_eq!(wide.cover((100, 56)), (0, 1, 592, 331), "cropped evenly from both sides");
    }

    #[test]
    fn spare_room_is_shared_to_the_last_pixel() {
        let placed = flex(&[10, 20, 30], 12, 101, 2);
        assert_eq!(placed.first().map(|(x, _)| *x), Some(12));
        assert_eq!(placed.last().map(|(x, w)| x + w), Some(12 + 101));
    }

    #[test]
    fn the_plain_copy_is_offered_only_for_formatted_text() {
        let mut text = record(Kind::Text, "hi");
        assert_eq!(also(&text), None);
        text.offers = std::sync::Arc::from(vec![
            (crate::clipboard::PLAIN.to_string(), b"hi".to_vec()),
            (crate::clipboard::HTML.to_string(), b"<b>hi</b>".to_vec()),
        ]);
        assert_eq!(also(&text), Some(t(Key::ClipPlain)));
    }

    #[test]
    fn the_panel_and_its_card_are_hidden_from_a_screen_capture() {
        let output = Rectangle::new((0, 0).into(), (1440, 900).into());
        let mut bar = Topbar::new(TopbarTheme::default());
        bar.clipboard_mut().add(record(Kind::Text, "private"));
        bar.toggle_popup(OpenPopup::Clipboard);
        bar.clipboard_mut().step(0);
        let slots = [(Slot::Clipboard(Control::Toggle), local_rect(1200, 5, 28, 24))];
        let mut popup = Vec::new();
        let panel = bar.layout_clipboard_popup(&painter(), &slots, output, 0, &mut popup).expect("panel");
        let mask = bar.clipboard_mask();
        assert_eq!(mask.first(), Some(&panel));
        assert_eq!(mask.len(), 2, "the preview card is masked too");
        assert_eq!(mask[1].loc.x + CARD_W + SP2, panel.loc.x);
        assert!(popup.iter().any(|(slot, _)| *slot == Slot::Clipboard(Control::Copy)));
    }

    #[test]
    fn the_wheel_moves_the_list_only_over_the_open_panel() {
        let output = Rectangle::new((0, 0).into(), (1440, 900).into());
        let mut bar = Topbar::new(TopbarTheme::default());
        bar.toggle_popup(OpenPopup::Clipboard);
        *bar.clipboard_mut() = with(40);
        let slots = [(Slot::Clipboard(Control::Toggle), local_rect(1200, 5, 28, 24))];
        let panel = bar.layout_clipboard_popup(&painter(), &slots, output, 0, &mut Vec::new()).expect("panel");
        let click = ScrollDelta::Wheel(glide_shell::scroll::WHEEL_CLICK_V120);
        let inside = Point::from((f64::from(panel.loc.x) + 60.0, f64::from(panel.loc.y) + 200.0));
        assert_eq!(bar.scroll_clipboard(click, Point::from((5.0, 5.0))), None);
        assert_eq!(bar.scroll_clipboard(click, inside), Some(true));
        assert!(bar.clipboard().selected > 0, "the row that came under the pointer is the selected one");
        bar.close_popup();
        assert_eq!(bar.scroll_clipboard(click, inside), None);
    }

    fn shot() -> Picture {
        let (w, h) = (480, 270);
        let mut pixels = Vec::with_capacity(w * h * 4);
        for y in (0..1080).step_by(4) {
            for x in (0..1920).step_by(4) {
                let page = (240..1680).contains(&x) && (140..960).contains(&y);
                let line = page && y % 90 < 6 && x > 640;
                pixels.extend(match (page, line) {
                    (_, true) => [208, 111, 47, 255],
                    (true, _) => [243, 246, 247, 255],
                    _ => [82, (58 + y / 40) as u8, (44 + x / 60) as u8, 255],
                });
            }
        }
        Picture { size: (1920, 1080), ..Picture::new((w as u32, h as u32), &pixels) }
    }

    fn sample() -> History {
        let now = now_unix();
        let mut history = History::default();
        let file = |name: &str, size| File { path: format!("/tmp/{name}").into(), size: Some(size) };
        let files =
            vec![file("кошторис.pdf", 188_000), file("план-поверху.png", 2_200_000), file("договір.docx", 47_000)];
        let items = [
            (Kind::Text, "sudo pacman -Syu", "Термінал", 7300),
            (Kind::Files(files), "кошторис.pdf і ще 2", "Файли", 3700),
            (
                Kind::Text,
                "Кошторис оновлено: додали монтаж і доставку, прибрали другий виїзд.\n\nРазом 48 200 грн, термін 12 робочих днів. Якщо все підходить, надішлю рахунок сьогодні до вечора.",
                "Повідомлення",
                1560,
            ),
            (Kind::Colour(Color::from_hex("#2F6FD0").expect("colour")), "#2F6FD0", "Firefox", 840),
            (Kind::Image(shot()), "Знімок екрана", "Знімок екрана", 480),
            (Kind::Link, "https://glide.example/docs/release-notes#clipboard", "Firefox", 120),
            (Kind::Text, "git log --oneline --graph --all", "Термінал", 5),
            (Kind::Text, "Київ, відділення № 14, отримувач Олена Коваль", "Файли", 900_000),
            (Kind::Text, "Дякуємо за звернення! Відповімо протягом робочого дня.", "Повідомлення", 900_000),
        ];
        for (index, (kind, text, source, age)) in items.into_iter().enumerate() {
            let mut item = record(kind, text);
            item.title = item.title.trim_start_matches("https://").to_string();
            item.source = source.into();
            item.app = if source == "Термінал" { "glide-terminal" } else { "firefox" }.into();
            item.mono = source == "Термінал";
            item.at = now - age;
            if index == 2 {
                item.offers = std::sync::Arc::from(vec![
                    item.offers[0].clone(),
                    (crate::clipboard::HTML.to_string(), b"<b>".to_vec()),
                ]);
            }
            history.add(item);
            if index > 6 {
                history.toggle_pin(index - 7);
            }
        }
        history.open();
        history
    }

    type Setup = (&'static str, fn(&mut History), usize);

    #[test]
    #[ignore = "writes preview PNGs to $GLIDE_CLIPBOARD_PREVIEW"]
    fn preview() {
        let Some(dir) = std::env::var_os("GLIDE_CLIPBOARD_PREVIEW") else {
            return;
        };
        crate::i18n::set_language(crate::i18n::Lang::Uk);
        let painter = painter();
        let mut icons = crate::icon::IconLoader::default();
        let select = |history: &mut History, index: usize| {
            history.selected = 0;
            history.step(index as isize);
        };
        let cases: [Setup; 9] = [
            ("text", |_| {}, 6),
            ("picture", |_| {}, 4),
            ("colour", |_| {}, 5),
            ("files", |history| history.filter = Filter::Files, 0),
            ("link", |_| {}, 3),
            (
                "search",
                |history| {
                    history.field.insert_str("кошт");
                },
                1,
            ),
            (
                "nothing",
                |history| {
                    history.field.insert_str("немає");
                },
                0,
            ),
            ("paused", |history| history.paused = true, 0),
            ("asking", |_| {}, 2),
        ];
        for appearance in [Appearance::Dark, Appearance::Light] {
            let theme = TopbarTheme::from_tokens(&Tokens::new(appearance, Accent::Blue));
            let mut save = |name: &str, history: &mut History| {
                history.measure(&painter);
                let size = Size::from((WIDTH, geometry(history).height));
                let panel = paint_panel(&painter, &theme, history, size, 2, Some(&mut icons)).expect("panel");
                let card = history.peeked().zip(history.card.as_ref()).map(|(record, card)| {
                    let size = Size::from((CARD_W, card_geometry(&painter, record, card).height));
                    paint_card(&painter, &theme, history, size, 2).expect("card")
                });
                let mut all = Canvas::new(WIDTH + CARD_W + SP2 + 32, size.h + 32, 2).expect("canvas");
                let ground = if theme.dark { Color::rgb(0x3a_3f55) } else { Color::rgb(0xc9_d3e0) };
                all.fill(all.full(), ground, 0.0);
                all.blit(&panel.buf, local_rect(16 + CARD_W + SP2, 16, panel.w, panel.h));
                if let Some(card) = card {
                    all.blit(&card.buf, local_rect(16, 16, card.w, card.h));
                }
                let (w, h) = ((all.w * 2) as u32, (all.h * 2) as u32);
                let png = glide_shell::image::Image::from_bgra(w, h, all.buf).expect("image").png().expect("png");
                let file = format!("clipboard-{name}-{appearance:?}.png").to_lowercase();
                std::fs::write(std::path::Path::new(&dir).join(file), png).expect("write");
            };
            for (name, setup, index) in cases {
                let mut history = sample();
                setup(&mut history);
                history.search();
                select(&mut history, index);
                history.asking = name == "asking";
                save(name, &mut history);
            }
            save("empty", &mut History::default());
            let mut strip = Canvas::new(APPLET_W * 4, BUTTON_HEIGHT, 2).expect("strip");
            strip.fill(strip.full(), theme.background, 0.0);
            for (index, state) in [(false, false), (true, false), (false, true), (true, true)].into_iter().enumerate() {
                draw_applet(&mut strip, &theme, state, index as i32 * APPLET_W, theme.muted);
            }
            let (w, h) = ((strip.w * 2) as u32, (strip.h * 2) as u32);
            let png = glide_shell::image::Image::from_bgra(w, h, strip.buf).expect("image").png().expect("png");
            let file = format!("clipboard-applet-{appearance:?}.png").to_lowercase();
            std::fs::write(std::path::Path::new(&dir).join(file), png).expect("write");
        }
    }
}
